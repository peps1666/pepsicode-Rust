//! Anthropic Messages wire encoding, error classification, and max_tokens step-down.
//!
//! 1:1 aligned with `pepsicode/llm/anthropic_wire.py`.

use pepsicode_protocol::{ChatMessage, ChatRole, ProviderThinkingBlock};
use regex::Regex;
use serde_json::{Map, Value, json};

const MAX_TOKENS_STEP_DOWN_TIERS: [u32; 4] = [32768, 16384, 8192, 4096];

#[derive(Debug, Clone)]
pub struct ToolSchema {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone)]
pub struct AnthropicRequestOptions {
    pub model: String,
    pub max_tokens: u32,
    pub system: Option<String>,
    pub tools: Vec<ToolSchema>,
    pub stream: bool,
    pub reasoning_effort: String,
    pub prompt_caching: bool,
}

/// Build the Anthropic `/v1/messages` URL from a configured `base_url`.
pub fn messages_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    if trimmed.ends_with("/v1/messages") {
        trimmed.to_string()
    } else if trimmed.ends_with("/v1") {
        format!("{trimmed}/messages")
    } else {
        format!("{trimmed}/v1/messages")
    }
}

/// Encode internal `ChatMessage` history into Anthropic Messages wire format.
///
/// Replays signed `thinking` / `redacted_thinking` blocks before `tool_use` blocks
/// and groups consecutive `tool_result` blocks into a single `user` turn.
pub fn encode_anthropic_messages(messages: &[ChatMessage]) -> (Option<String>, Vec<Value>) {
    let mut system_parts: Vec<String> = Vec::new();
    let mut wire_msgs: Vec<Value> = Vec::new();
    let mut pending_thinking: Vec<Value> = Vec::new();
    let mut pending_assistant_blocks: Vec<Value> = Vec::new();
    let mut pending_tool_results: Vec<Value> = Vec::new();

    let flush_assistant = |wire: &mut Vec<Value>, blocks: &mut Vec<Value>| {
        if !blocks.is_empty() {
            wire.push(json!({
                "role": "assistant",
                "content": std::mem::take(blocks),
            }));
        }
    };
    let flush_tool_results = |wire: &mut Vec<Value>, results: &mut Vec<Value>| {
        if !results.is_empty() {
            wire.push(json!({
                "role": "user",
                "content": std::mem::take(results),
            }));
        }
    };

    for msg in messages {
        let Some(role) = msg.role else {
            continue;
        };
        match role {
            ChatRole::System => {
                if let Some(c) = msg.content.as_deref()
                    && !c.trim().is_empty()
                {
                    system_parts.push(c.to_string());
                }
            }
            ChatRole::AssistantThinking => {
                flush_tool_results(&mut wire_msgs, &mut pending_tool_results);
                if let Some(blocks) = &msg.blocks {
                    for b in blocks {
                        match b {
                            ProviderThinkingBlock::Thinking {
                                thinking,
                                signature,
                            } => {
                                let mut obj = Map::new();
                                obj.insert("type".into(), json!("thinking"));
                                obj.insert("thinking".into(), json!(thinking));
                                if !signature.is_empty() {
                                    obj.insert("signature".into(), json!(signature));
                                }
                                pending_thinking.push(Value::Object(obj));
                            }
                            ProviderThinkingBlock::RedactedThinking { data } => {
                                pending_thinking.push(json!({
                                    "type": "redacted_thinking",
                                    "data": data,
                                }));
                            }
                        }
                    }
                }
            }
            ChatRole::AssistantToolCall => {
                flush_tool_results(&mut wire_msgs, &mut pending_tool_results);
                pending_assistant_blocks.append(&mut pending_thinking);
                let id = msg.tool_use_id.as_deref().unwrap_or("call");
                let name = msg.tool_name.as_deref().unwrap_or("unknown");
                let input = msg.input.clone().unwrap_or_else(|| json!({}));
                pending_assistant_blocks.push(json!({
                    "type": "tool_use",
                    "id": id,
                    "name": name,
                    "input": input,
                }));
            }
            ChatRole::Assistant | ChatRole::AssistantProgress => {
                flush_tool_results(&mut wire_msgs, &mut pending_tool_results);
                pending_assistant_blocks.append(&mut pending_thinking);
                let text = msg.content.as_deref().unwrap_or("");
                if !text.is_empty() {
                    pending_assistant_blocks.push(json!({
                        "type": "text",
                        "text": text,
                    }));
                }
                flush_assistant(&mut wire_msgs, &mut pending_assistant_blocks);
            }
            ChatRole::ToolResult => {
                flush_assistant(&mut wire_msgs, &mut pending_assistant_blocks);
                let tool_use_id = msg.tool_use_id.as_deref().unwrap_or("call");
                let content = msg.content.as_deref().unwrap_or("");
                let is_error = msg.is_error.unwrap_or(false);
                pending_tool_results.push(json!({
                    "type": "tool_result",
                    "tool_use_id": tool_use_id,
                    "content": content,
                    "is_error": is_error,
                }));
            }
            ChatRole::User => {
                flush_assistant(&mut wire_msgs, &mut pending_assistant_blocks);
                flush_tool_results(&mut wire_msgs, &mut pending_tool_results);
                let content = msg.content.as_deref().unwrap_or("");
                wire_msgs.push(json!({
                    "role": "user",
                    "content": content,
                }));
            }
        }
    }

    flush_assistant(&mut wire_msgs, &mut pending_assistant_blocks);
    flush_tool_results(&mut wire_msgs, &mut pending_tool_results);

    let system = if system_parts.is_empty() {
        None
    } else {
        Some(system_parts.join("\n\n"))
    };
    (system, wire_msgs)
}

/// Construct the Anthropic Messages JSON request body (never contains auth headers).
pub fn build_anthropic_request_body(
    messages: &[ChatMessage],
    options: &AnthropicRequestOptions,
) -> Value {
    let (msg_system, wire_messages) = encode_anthropic_messages(messages);
    let mut body = Map::new();
    body.insert("model".into(), json!(options.model));
    body.insert("max_tokens".into(), json!(options.max_tokens));
    body.insert("stream".into(), json!(options.stream));
    body.insert("messages".into(), Value::Array(wire_messages));

    let combined_system = match (&options.system, msg_system) {
        (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
        (Some(a), None) => Some(a.clone()),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    if let Some(sys) = combined_system {
        if options.prompt_caching {
            body.insert(
                "system".into(),
                json!([{
                    "type": "text",
                    "text": sys,
                    "cache_control": {"type": "ephemeral"},
                }]),
            );
        } else {
            body.insert("system".into(), json!(sys));
        }
    }

    if !options.tools.is_empty() {
        let mut tool_defs: Vec<Value> = options
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.input_schema,
                })
            })
            .collect();
        if options.prompt_caching
            && let Some(last) = tool_defs.last_mut()
            && let Some(obj) = last.as_object_mut()
        {
            obj.insert("cache_control".into(), json!({"type": "ephemeral"}));
        }
        body.insert("tools".into(), Value::Array(tool_defs));
    }

    Value::Object(body)
}

pub fn extract_error_message(data: &Value, status: u16) -> String {
    if let Some(msg) = data
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
    {
        let trimmed = msg.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("<!doctype html") || lower.contains("<html") {
            return format!(
                "Model provider request failed (HTTP {status}): The provider returned an HTML error page"
            );
        }
        if trimmed.len() > 1000 {
            let cut: String = trimmed.chars().take(997).collect();
            return format!("{}...", cut.trim_end());
        }
        return trimmed.to_string();
    }
    format!("Model request failed: {status}")
}

pub fn is_context_overflow(data: &Value, status: u16) -> bool {
    if status == 413 {
        return true;
    }
    if status != 400 {
        return false;
    }
    if let Some(err) = data.get("error").and_then(Value::as_object) {
        for key in ["type", "code"] {
            if let Some(code) = err.get(key).and_then(Value::as_str)
                && matches!(
                    code,
                    "context_length_exceeded" | "prompt_too_long" | "request_too_large"
                )
            {
                return true;
            }
        }
    }
    let msg = extract_error_message(data, status).to_ascii_lowercase();
    let re = Regex::new(
        r"prompt (?:is )?too long|request (?:is )?too large|maximum context length|context (?:length|window|limit).{0,80}(?:exceed|too (?:long|large))|too many input tokens",
    )
    .expect("valid regex");
    re.is_match(&msg)
}

pub fn max_tokens_step_down(data: &Value, status: u16, requested: u32) -> Option<u32> {
    if status != 400 || requested <= 4096 || is_context_overflow(data, status) {
        return None;
    }
    let msg = extract_error_message(data, status).to_ascii_lowercase();
    if !(msg.contains("max_tokens")
        || msg.contains("max_output_tokens")
        || msg.contains("max_completion_tokens"))
    {
        return None;
    }
    if msg.contains("budget_tokens") || msg.contains("at least") || msg.contains("positive integer")
    {
        return None;
    }
    MAX_TOKENS_STEP_DOWN_TIERS
        .into_iter()
        .find(|&tier| tier < requested)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_thinking_tool_call_and_tool_result_turns() {
        let msgs = vec![
            ChatMessage {
                role: Some(ChatRole::System),
                content: Some("You are PepsiCode.".into()),
                ..Default::default()
            },
            ChatMessage {
                role: Some(ChatRole::User),
                content: Some("Inspect main.rs".into()),
                ..Default::default()
            },
            ChatMessage {
                role: Some(ChatRole::AssistantThinking),
                blocks: Some(vec![ProviderThinkingBlock::Thinking {
                    thinking: "check file".into(),
                    signature: "sig-1".into(),
                }]),
                ..Default::default()
            },
            ChatMessage {
                role: Some(ChatRole::AssistantToolCall),
                tool_use_id: Some("tu_1".into()),
                tool_name: Some("read_file".into()),
                input: Some(json!({"path": "main.rs"})),
                ..Default::default()
            },
            ChatMessage {
                role: Some(ChatRole::ToolResult),
                tool_use_id: Some("tu_1".into()),
                content: Some("fn main() {}".into()),
                is_error: Some(false),
                ..Default::default()
            },
        ];

        let (sys, wire) = encode_anthropic_messages(&msgs);
        assert_eq!(sys.as_deref(), Some("You are PepsiCode."));
        assert_eq!(wire.len(), 3);
        assert_eq!(wire[1]["role"], "assistant");
        assert_eq!(wire[1]["content"][0]["type"], "thinking");
        assert_eq!(wire[1]["content"][0]["signature"], "sig-1");
        assert_eq!(wire[1]["content"][1]["type"], "tool_use");
        assert_eq!(wire[2]["role"], "user");
        assert_eq!(wire[2]["content"][0]["type"], "tool_result");
    }

    #[test]
    fn steps_down_max_tokens_on_400_upper_bound() {
        let err = json!({"error": {"message": "max_tokens: 32768 exceeds maximum allowed"}});
        assert_eq!(max_tokens_step_down(&err, 400, 32768), Some(16384));
        assert!(is_context_overflow(
            &json!({"error": {"type": "prompt_too_long", "message": "too long"}}),
            400
        ));
    }
}
