//! ACP v1 JSON-RPC 2.0 stdio server for IDE integration (`pepsicode acp`).
//!
//! Supports `initialize`, `authenticate`, `session/new`, `session/load`,
//! `session/list`, `session/set_mode`, `session/cancel`, and `session/prompt`
//! with streaming `session/update` notifications.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use pepsicode_config::{ConfigPaths, load_runtime_config};
use pepsicode_core::{
    AgentEvent, AgentTurnOptions, AutoApproveBackend, ContextManager, HookEngine,
    PermissionManager, ToolRegistry, run_agent_turn_stream,
};
use pepsicode_execution::{
    ExecutionJournal, ExecutionScope, FileSystemService, RequestBudget, execution_journal_dir,
};
use pepsicode_llm::{AnthropicConfig, AnthropicModelAdapter, AsyncModelAdapter};
use pepsicode_protocol::ChatMessage;
use pepsicode_session::{SessionData, SessionStore};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct AcpSession {
    data: SessionData,
    messages: Vec<ChatMessage>,
    permissions: Arc<PermissionManager>,
    fs: Arc<FileSystemService>,
    hooks: Arc<HookEngine>,
    context: ContextManager,
    registry: Arc<ToolRegistry>,
    todos: Arc<Mutex<Vec<Value>>>,
    scope: Arc<ExecutionScope>,
    model: Arc<dyn AsyncModelAdapter>,
}

/// Run the ACP v1 JSON-RPC 2.0 server over stdin/stdout until EOF.
pub async fn run_acp_stdio(default_cwd: PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    let stdin = BufReader::new(tokio::io::stdin());
    let mut lines = stdin.lines();
    let stdout = Arc::new(tokio::sync::Mutex::new(tokio::io::stdout()));
    let paths = ConfigPaths::default_paths();
    let mut active: Option<AcpSession> = None;

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let id = req.get("id").cloned();
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        let reply: Result<Value, String> = match method {
            "initialize" => Ok(json!({
                "protocolVersion": 1,
                "agentInfo": {
                    "name": "pepsicode",
                    "version": env!("CARGO_PKG_VERSION"),
                    "runtime": "rust"
                },
                "agentCapabilities": {
                    "loadSession": true,
                    "promptCapabilities": {"image": false, "embeddedContext": true}
                }
            })),
            "authenticate" => Ok(json!({"authenticated": true})),
            "session/list" => {
                let store = SessionStore::new(paths.clone());
                let items: Vec<Value> = store
                    .list_sessions()
                    .into_iter()
                    .map(|s| {
                        json!({
                            "sessionId": s.session_id,
                            "cwd": s.workspace,
                            "title": s.first_message,
                            "updatedAt": s.updated_at,
                        })
                    })
                    .collect();
                Ok(json!({"sessions": items}))
            }
            "session/new" => {
                let cwd = params
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(PathBuf::from)
                    .unwrap_or_else(|| default_cwd.clone());
                build_acp_session(cwd, paths.clone(), None).map(|sess| {
                    let sid = sess.data.session_id.clone();
                    active = Some(sess);
                    json!({"sessionId": sid})
                })
            }
            "session/load" => {
                let sid = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let store = SessionStore::new(paths.clone());
                match store.load_session(sid) {
                    Ok(loaded) => {
                        let cwd = if loaded.workspace.is_empty() {
                            default_cwd.clone()
                        } else {
                            PathBuf::from(&loaded.workspace)
                        };
                        build_acp_session(cwd, paths.clone(), Some(loaded)).map(|sess| {
                            let id_str = sess.data.session_id.clone();
                            active = Some(sess);
                            json!({"sessionId": id_str})
                        })
                    }
                    Err(e) => Err(e.to_string()),
                }
            }
            "session/set_mode" => {
                let mode = params
                    .get("modeId")
                    .or_else(|| params.get("mode"))
                    .and_then(Value::as_str)
                    .unwrap_or("default");
                if let Some(sess) = active.as_mut() {
                    if mode == "plan" {
                        let pf = paths
                            .pepsi_code_dir
                            .join("plans")
                            .join(format!("{}.md", sess.data.session_id));
                        sess.permissions.enter_plan_mode(pf);
                    } else {
                        sess.permissions.exit_plan_mode();
                    }
                    Ok(json!({"modeId": sess.permissions.mode().as_str()}))
                } else {
                    Err("No active session".into())
                }
            }
            "session/cancel" => {
                if let Some(sess) = active.as_ref() {
                    sess.scope.cancellation.cancel();
                }
                Ok(json!({"cancelled": true}))
            }
            "session/prompt" => {
                let text = extract_prompt_text(&params);
                if text.trim().is_empty() {
                    Err("Empty prompt".into())
                } else if let Some(sess) = active.as_mut() {
                    let sid = sess.data.session_id.clone();
                    let out_notify = Arc::clone(&stdout);
                    let res = run_agent_turn_stream(
                        sess.model.as_ref(),
                        &sess.scope,
                        &sess.fs,
                        &sess.permissions,
                        &sess.hooks,
                        &mut sess.context,
                        &sess.registry,
                        &sess.todos,
                        &mut sess.messages,
                        &text,
                        &AgentTurnOptions::default(),
                        |ev| {
                            let note = match ev {
                                AgentEvent::MessageDelta(delta) => Some(json!({
                                    "jsonrpc": "2.0",
                                    "method": "session/update",
                                    "params": {
                                        "sessionId": sid,
                                        "update": {
                                            "sessionUpdate": "agent_message_chunk",
                                            "content": {"type": "text", "text": delta}
                                        }
                                    }
                                })),
                                AgentEvent::ToolCall {
                                    call_id,
                                    tool_name,
                                    input,
                                } => Some(json!({
                                    "jsonrpc": "2.0",
                                    "method": "session/update",
                                    "params": {
                                        "sessionId": sid,
                                        "update": {
                                            "sessionUpdate": "tool_call",
                                            "toolCallId": call_id,
                                            "title": tool_name,
                                            "rawInput": input
                                        }
                                    }
                                })),
                                _ => None,
                            };
                            if let Some(payload) = note {
                                let writer = Arc::clone(&out_notify);
                                tokio::spawn(async move {
                                    let mut guard = writer.lock().await;
                                    let _ =
                                        guard.write_all(format!("{payload}\n").as_bytes()).await;
                                    let _ = guard.flush().await;
                                });
                            }
                        },
                    )
                    .await;

                    sess.data.messages = sess
                        .messages
                        .iter()
                        .filter_map(|m| serde_json::to_value(m).ok())
                        .collect();
                    let store = SessionStore::new(paths.clone());
                    let _ = store.save_session(&mut sess.data);

                    match res {
                        Ok(outcome) => Ok(json!({
                            "stopReason": "end_turn",
                            "content": outcome.final_text,
                            "steps": outcome.steps,
                        })),
                        Err(e) => Err(e.to_string()),
                    }
                } else {
                    Err("Call session/new before session/prompt".into())
                }
            }
            other => Err(format!("Unsupported ACP method: {other}")),
        };

        if let Some(req_id) = id {
            let response = match reply {
                Ok(result) => json!({"jsonrpc": "2.0", "id": req_id, "result": result}),
                Err(msg) => {
                    json!({"jsonrpc": "2.0", "id": req_id, "error": {"code": -32000, "message": msg}})
                }
            };
            let mut guard = stdout.lock().await;
            guard.write_all(format!("{response}\n").as_bytes()).await?;
            guard.flush().await?;
        }
    }
    Ok(())
}

fn extract_prompt_text(params: &Value) -> String {
    if let Some(s) = params.get("prompt").and_then(Value::as_str) {
        return s.to_string();
    }
    if let Some(arr) = params.get("prompt").and_then(Value::as_array) {
        return arr
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
    }
    params
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn build_acp_session(
    cwd: PathBuf,
    paths: ConfigPaths,
    existing: Option<SessionData>,
) -> Result<AcpSession, String> {
    let env_map: BTreeMap<String, String> = std::env::vars().collect();
    let cfg = load_runtime_config(&paths, &cwd, &env_map).map_err(|e| e.to_string())?;
    let acfg = AnthropicConfig::from_runtime_config(&cfg);
    let model = Arc::new(AnthropicModelAdapter::new(acfg).map_err(|e| e.to_string())?);

    let data = existing.unwrap_or_else(|| SessionData::new(cwd.display().to_string()));
    let messages: Vec<ChatMessage> = data
        .messages
        .iter()
        .filter_map(|v| serde_json::from_value(v.clone()).ok())
        .collect();
    let journal = Arc::new(ExecutionJournal::new(
        execution_journal_dir(&paths, &cwd).join(format!("{}.jsonl", data.session_id)),
    ));
    let budget = RequestBudget::new(cfg.budget_limit_usd, cfg.model_request_limit, 0)
        .map_err(|e| e.to_string())?;
    let scope = Arc::new(ExecutionScope::new(&cwd, Some(budget), Some(journal), None));

    Ok(AcpSession {
        data,
        messages,
        permissions: Arc::new(PermissionManager::new(&cwd, Arc::new(AutoApproveBackend))),
        fs: Arc::new(FileSystemService::new(paths.clone())),
        hooks: Arc::new(HookEngine::default()),
        context: ContextManager::new(paths),
        registry: Arc::new(ToolRegistry::default()),
        todos: Arc::new(Mutex::new(Vec::new())),
        scope,
        model,
    })
}
