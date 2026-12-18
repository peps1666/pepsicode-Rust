//! Streaming multi-step agent loop coordinating the LLM adapter, Hooks v2,
//! `PermissionManager`, `ExecutionScope` journal/budget, and `ToolRegistry`.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use pepsicode_execution::ExecutionScope;
use pepsicode_llm::{AsyncModelAdapter, LlmError};
use pepsicode_protocol::{
    AssistantTextStream, ChatMessage, ChatRole, ProviderThinkingBlock, StreamToken, ToolCall,
    Usage, parse_assistant_text,
};
use serde_json::{Map, Value, json};
use thiserror::Error;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::context::{ContextManager, build_system_prompt};
use crate::hooks::{HookDecision, HookEngine};
use crate::permissions::PermissionManager;
use crate::tools::{ToolCapability, ToolContext, ToolOutput, ToolRegistry};

#[derive(Debug, Error)]
pub enum AgentLoopError {
    #[error("Model error: {0}")]
    Model(#[from] LlmError),
    #[error("Turn cancelled: {0}")]
    Cancelled(String),
    #[error("Max steps reached ({0}) without completing the turn")]
    MaxStepsReached(usize),
}

/// Real-time events emitted during a streaming agent turn (consumed by both TUI and WS server).
#[derive(Debug, Clone)]
pub enum AgentEvent {
    MessageStart,
    MessageDelta(String),
    MessageEnd {
        content: String,
        entry_id: String,
    },
    ThinkingStart,
    ThinkingDelta(String),
    ThinkingEnd,
    ToolCall {
        call_id: String,
        tool_name: String,
        input: Value,
    },
    ToolResult {
        call_id: String,
        tool_name: String,
        content: String,
        is_error: bool,
        status: String,
        duration_ms: i64,
        exit_code: Option<i32>,
    },
    RequestRetry(Value),
    UsageUpdate(Usage),
    TurnEnd {
        final_text: String,
        steps: usize,
        usage: Usage,
    },
}

#[derive(Debug, Clone)]
pub struct AgentTurnOptions {
    pub max_steps: usize,
    pub repeat_tool_limit: usize,
}

impl Default for AgentTurnOptions {
    fn default() -> Self {
        Self {
            max_steps: 40,
            repeat_tool_limit: 8,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TurnOutcome {
    pub final_text: String,
    pub steps: usize,
    pub usage: Usage,
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[allow(clippy::too_many_arguments)]
pub async fn run_agent_turn_stream<F>(
    model: &dyn AsyncModelAdapter,
    scope: &ExecutionScope,
    fs: &pepsicode_execution::FileSystemService,
    permissions: &PermissionManager,
    hooks: &HookEngine,
    context: &mut ContextManager,
    registry: &ToolRegistry,
    todos: &Mutex<Vec<Value>>,
    messages: &mut Vec<ChatMessage>,
    user_input: &str,
    options: &AgentTurnOptions,
    mut on_event: F,
) -> Result<TurnOutcome, AgentLoopError>
where
    F: FnMut(AgentEvent),
{
    let user_entry_id = Uuid::new_v4().simple().to_string();
    messages.push(ChatMessage {
        role: Some(ChatRole::User),
        content: Some(user_input.to_string()),
        entry_id: Some(user_entry_id),
        ..Default::default()
    });

    let mut total_usage = Usage::default();
    let mut repeat_counts: HashMap<String, usize> = HashMap::new();

    for step_idx in 0..options.max_steps {
        let steps = step_idx + 1;
        scope
            .check_cancelled()
            .map_err(|e| AgentLoopError::Cancelled(e.to_string()))?;

        context.compact_if_needed(messages);
        let plan_path = permissions.plan_file_path();
        let system_prompt = build_system_prompt(
            permissions.workspace_root(),
            permissions.mode(),
            permissions.access_mode(),
            plan_path.as_deref(),
        );
        let schemas = registry.schemas();

        let (tx, mut rx) = mpsc::unbounded_channel();
        let stream_fut = model.stream_turn(scope, messages, Some(&system_prompt), &schemas, tx);

        let mut text_stream = AssistantTextStream::new();
        let mut raw_text = String::new();
        let mut msg_started = false;
        let mut thinking_started = false;
        let mut thinking_blocks: Vec<ProviderThinkingBlock> = Vec::new();
        let mut pending_calls: Vec<(String, String, String)> = Vec::new();

        let consume_fut = async {
            while let Some(tok) = rx.recv().await {
                match tok {
                    StreamToken::Text { content } => {
                        raw_text.push_str(&content);
                        let visible = text_stream.feed(&content);
                        if !visible.is_empty() {
                            if !msg_started {
                                msg_started = true;
                                on_event(AgentEvent::MessageStart);
                            }
                            on_event(AgentEvent::MessageDelta(visible));
                        }
                    }
                    StreamToken::Thinking {
                        content,
                        thinking_block,
                    } => {
                        if !content.is_empty() {
                            if !thinking_started {
                                thinking_started = true;
                                on_event(AgentEvent::ThinkingStart);
                            }
                            on_event(AgentEvent::ThinkingDelta(content));
                        }
                        if let Some(block) = thinking_block {
                            if thinking_started {
                                thinking_started = false;
                                on_event(AgentEvent::ThinkingEnd);
                            }
                            thinking_blocks.push(block);
                        }
                    }
                    StreamToken::ToolUse {
                        tool_name,
                        tool_id,
                        tool_input_partial,
                    } => {
                        if let Some(name) = tool_name {
                            let id = tool_id.unwrap_or_else(|| Uuid::new_v4().simple().to_string());
                            pending_calls.push((id, name, tool_input_partial));
                        } else if let Some(last) = pending_calls.last_mut() {
                            last.2.push_str(&tool_input_partial);
                        }
                    }
                    StreamToken::Usage { usage } => {
                        on_event(AgentEvent::UsageUpdate(usage));
                    }
                    StreamToken::Retry { retry } => {
                        on_event(AgentEvent::RequestRetry(retry));
                    }
                    StreamToken::Done { .. } => {}
                }
            }
        };

        let (stream_res, _) = tokio::join!(stream_fut, consume_fut);
        if let Some(usage) = stream_res? {
            total_usage.input_tokens += usage.input_tokens;
            total_usage.output_tokens += usage.output_tokens;
            total_usage.cache_read_tokens += usage.cache_read_tokens;
            total_usage.cache_write_tokens += usage.cache_write_tokens;
        }

        if thinking_started {
            on_event(AgentEvent::ThinkingEnd);
        }
        let trailing = text_stream.finish();
        if !trailing.is_empty() {
            if !msg_started {
                msg_started = true;
                on_event(AgentEvent::MessageStart);
            }
            on_event(AgentEvent::MessageDelta(trailing));
        }

        if !thinking_blocks.is_empty() {
            messages.push(ChatMessage {
                role: Some(ChatRole::AssistantThinking),
                blocks: Some(thinking_blocks),
                ..Default::default()
            });
        }

        let (cleaned_text, _) = parse_assistant_text(&raw_text);

        if pending_calls.is_empty() {
            let entry_id = Uuid::new_v4().simple().to_string();
            if msg_started || !cleaned_text.is_empty() {
                if !msg_started {
                    on_event(AgentEvent::MessageStart);
                    on_event(AgentEvent::MessageDelta(cleaned_text.clone()));
                }
                on_event(AgentEvent::MessageEnd {
                    content: cleaned_text.clone(),
                    entry_id: entry_id.clone(),
                });
            }
            messages.push(ChatMessage {
                role: Some(ChatRole::Assistant),
                content: Some(cleaned_text.clone()),
                entry_id: Some(entry_id),
                ..Default::default()
            });
            let final_text = cleaned_text;
            on_event(AgentEvent::TurnEnd {
                final_text: final_text.clone(),
                steps,
                usage: total_usage,
            });
            return Ok(TurnOutcome {
                final_text,
                steps,
                usage: total_usage,
            });
        }

        // Preserve any assistant progress text emitted before tool calls
        if !cleaned_text.is_empty() {
            if msg_started {
                let entry_id = Uuid::new_v4().simple().to_string();
                on_event(AgentEvent::MessageEnd {
                    content: cleaned_text.clone(),
                    entry_id,
                });
            }
            messages.push(ChatMessage {
                role: Some(ChatRole::AssistantProgress),
                content: Some(cleaned_text),
                ..Default::default()
            });
        }

        let tool_calls: Vec<ToolCall> = pending_calls
            .into_iter()
            .map(|(id, name, raw_json)| {
                let input = if raw_json.trim().is_empty() {
                    json!({})
                } else {
                    serde_json::from_str::<Value>(&raw_json)
                        .unwrap_or_else(|_| json!({"_raw": raw_json}))
                };
                ToolCall {
                    id,
                    tool_name: name,
                    input,
                }
            })
            .collect();

        for call in &tool_calls {
            messages.push(ChatMessage {
                role: Some(ChatRole::AssistantToolCall),
                tool_use_id: Some(call.id.clone()),
                tool_name: Some(call.tool_name.clone()),
                input: Some(call.input.clone()),
                ..Default::default()
            });
            on_event(AgentEvent::ToolCall {
                call_id: call.id.clone(),
                tool_name: call.tool_name.clone(),
                input: call.input.clone(),
            });
        }

        for call in tool_calls {
            scope
                .check_cancelled()
                .map_err(|e| AgentLoopError::Cancelled(e.to_string()))?;

            let repeat_key = format!(
                "{}:{}",
                call.tool_name,
                serde_json::to_string(&call.input).unwrap_or_default()
            );
            let count = repeat_counts.entry(repeat_key).or_insert(0);
            *count += 1;
            let started_at = unix_ms();
            let timer = Instant::now();

            let mut output = if *count > options.repeat_tool_limit {
                ToolOutput::err(
                    "blocked",
                    format!(
                        "Stopped repeated identical call to '{}' ({} times); change approach or explain blocker.",
                        call.tool_name, *count
                    ),
                )
            } else if let Some(tool) = registry.get(&call.tool_name) {
                let mutating = tool.capability() != ToolCapability::ReadOnly;
                let hook_decision = hooks.run_pre_tool(
                    scope,
                    permissions.mode(),
                    &call.tool_name,
                    &call.input,
                    permissions.workspace_root(),
                );
                match hook_decision {
                    HookDecision::Block { reason } => ToolOutput::err("blocked", reason),
                    HookDecision::Allow { .. } => {
                        let mut started_rec = Map::new();
                        started_rec.insert("call_id".into(), json!(call.id));
                        started_rec.insert("tool".into(), json!(call.tool_name));
                        started_rec.insert("mutating".into(), json!(mutating));
                        let _ = scope.record("tool/started", started_rec);

                        let tctx = ToolContext {
                            cwd: permissions.workspace_root(),
                            scope,
                            fs,
                            permissions,
                            todos,
                        };
                        let res = tool.execute(&tctx, call.input.clone()).await;

                        let mut settled_rec = Map::new();
                        settled_rec.insert("call_id".into(), json!(call.id));
                        settled_rec.insert("tool".into(), json!(call.tool_name));
                        settled_rec.insert("state".into(), json!(res.status));
                        let effect_state = if res.status == "timed_out" && mutating {
                            scope.mark_unknown(&call.id, Map::new());
                            "unknown"
                        } else if res.is_error {
                            "none"
                        } else {
                            "committed"
                        };
                        settled_rec.insert("effect_state".into(), json!(effect_state));
                        let _ = scope.record("tool/settled", settled_rec);
                        res
                    }
                }
            } else {
                ToolOutput::err("error", format!("Unknown tool: {}", call.tool_name))
            };

            output.content = context.bound_tool_output(&call.tool_name, &output.content);
            let duration_ms = timer.elapsed().as_millis() as i64;

            messages.push(ChatMessage {
                role: Some(ChatRole::ToolResult),
                tool_use_id: Some(call.id.clone()),
                tool_name: Some(call.tool_name.clone()),
                content: Some(output.content.clone()),
                is_error: Some(output.is_error),
                started_at: Some(started_at),
                duration_ms: Some(duration_ms),
                tool_status: Some(output.status.clone()),
                exit_code: output.exit_code,
                ..Default::default()
            });

            on_event(AgentEvent::ToolResult {
                call_id: call.id,
                tool_name: call.tool_name,
                content: output.content,
                is_error: output.is_error,
                status: output.status,
                duration_ms,
                exit_code: output.exit_code,
            });
        }
    }

    Err(AgentLoopError::MaxStepsReached(options.max_steps))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tempfile::TempDir;

    use pepsicode_config::ConfigPaths;
    use pepsicode_execution::{ExecutionJournal, FileSystemService, RequestBudget};
    use pepsicode_llm::MockModelAdapter;
    use pepsicode_protocol::{AgentStep, AgentStepType};

    use crate::permissions::AutoApproveBackend;

    #[tokio::test]
    async fn runs_multi_step_tool_call_and_atomic_file_edit() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("hello.txt"), "hello world\n").unwrap();

        let paths = ConfigPaths::from_home(tmp.path().join("home"));
        let journal = Arc::new(ExecutionJournal::new(
            paths.executions_dir().join("t.jsonl"),
        ));
        let budget = RequestBudget::new(None, 20, 0).unwrap();
        let scope = ExecutionScope::new(&ws, Some(budget), Some(journal), None);
        let fs_svc = FileSystemService::new(paths.clone());
        let pm = PermissionManager::new(&ws, Arc::new(AutoApproveBackend));
        let hooks = HookEngine::default();
        let mut ctx = ContextManager::new(paths);
        let registry = ToolRegistry::default();
        let todos = Mutex::new(Vec::new());

        let mock = MockModelAdapter::new(vec![
            AgentStep {
                step_type: AgentStepType::ToolCalls,
                content: String::new(),
                kind: None,
                calls: vec![ToolCall {
                    id: "c1".into(),
                    tool_name: "read_file".into(),
                    input: json!({"path": "hello.txt"}),
                }],
                content_kind: None,
                thinking_blocks: Vec::new(),
                diagnostics: None,
            },
            AgentStep {
                step_type: AgentStepType::ToolCalls,
                content: String::new(),
                kind: None,
                calls: vec![ToolCall {
                    id: "c2".into(),
                    tool_name: "edit_file".into(),
                    input: json!({
                        "path": "hello.txt",
                        "old_text": "hello world",
                        "new_text": "hello rust"
                    }),
                }],
                content_kind: None,
                thinking_blocks: Vec::new(),
                diagnostics: None,
            },
            AgentStep {
                step_type: AgentStepType::Assistant,
                content: "<final>Updated hello.txt to hello rust.</final>".into(),
                kind: None,
                calls: Vec::new(),
                content_kind: None,
                thinking_blocks: Vec::new(),
                diagnostics: None,
            },
        ]);

        let mut messages = Vec::new();
        let mut seen_events = Vec::new();
        let outcome = run_agent_turn_stream(
            &mock,
            &scope,
            &fs_svc,
            &pm,
            &hooks,
            &mut ctx,
            &registry,
            &todos,
            &mut messages,
            "Update hello.txt",
            &AgentTurnOptions::default(),
            |ev| seen_events.push(ev),
        )
        .await
        .unwrap();

        assert_eq!(outcome.final_text, "Updated hello.txt to hello rust.");
        assert_eq!(outcome.steps, 3);
        assert_eq!(
            std::fs::read_to_string(ws.join("hello.txt")).unwrap(),
            "hello rust\n"
        );
        assert!(
            seen_events
                .iter()
                .any(|e| matches!(e, AgentEvent::TurnEnd { .. }))
        );
    }
}
