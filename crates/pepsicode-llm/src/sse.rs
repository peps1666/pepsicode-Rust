//! Parse Anthropic Server-Sent Events and assemble `StreamToken` sequences.
//!
//! 1:1 port of `pepsicode/llm/anthropic_sse.py`.

use std::collections::HashMap;

use pepsicode_protocol::{ProviderThinkingBlock, StreamToken, Usage};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub struct SseEvent {
    pub event: String,
    pub data: Value,
}

/// Parse a single SSE event block separated by blank lines.
pub fn parse_sse_event(block: &str) -> Option<SseEvent> {
    let mut event_type: Option<String> = None;
    let mut data: Option<Value> = None;

    for line in block.lines() {
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            event_type = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("data:") {
            let trimmed = rest.trim();
            if trimmed.is_empty() {
                continue;
            }
            data = match serde_json::from_str::<Value>(trimmed) {
                Ok(v) => Some(v),
                Err(_) => Some(Value::String(trimmed.to_string())),
            };
        }
    }

    match (event_type, data) {
        (Some(event), Some(data)) => Some(SseEvent { event, data }),
        _ => None,
    }
}

#[derive(Debug, Default)]
pub struct SseStreamDecoder {
    usage: Usage,
    thinking_blocks: HashMap<u64, ProviderThinkingBlock>,
}

impl SseStreamDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn process_event(&mut self, event: &SseEvent) -> Vec<StreamToken> {
        let Some(data) = event.data.as_object() else {
            return Vec::new();
        };
        let mut out = Vec::new();

        match event.event.as_str() {
            "message_start" | "message_delta" => {
                let source = if event.event == "message_start" {
                    data.get("message").and_then(Value::as_object)
                } else {
                    Some(data)
                };
                if let Some(usage_obj) = source
                    .and_then(|s| s.get("usage"))
                    .and_then(Value::as_object)
                {
                    if event.event == "message_start" {
                        self.usage = Usage::default();
                    }
                    merge_anthropic_usage(&mut self.usage, usage_obj);
                    if self.usage.input_tokens > 0
                        || self.usage.output_tokens > 0
                        || self.usage.cache_read_tokens > 0
                        || self.usage.cache_write_tokens > 0
                    {
                        out.push(StreamToken::Usage { usage: self.usage });
                    }
                }
            }
            "content_block_start" => {
                let Some(block) = data.get("content_block").and_then(Value::as_object) else {
                    return out;
                };
                let index = data.get("index").and_then(Value::as_u64).unwrap_or(0);
                match block.get("type").and_then(Value::as_str) {
                    Some("tool_use") => {
                        out.push(StreamToken::ToolUse {
                            tool_name: block
                                .get("name")
                                .and_then(Value::as_str)
                                .map(ToString::to_string),
                            tool_id: block
                                .get("id")
                                .and_then(Value::as_str)
                                .map(ToString::to_string),
                            tool_input_partial: String::new(),
                        });
                    }
                    Some("thinking") => {
                        let initial = block
                            .get("thinking")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let signature = block
                            .get("signature")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        self.thinking_blocks.insert(
                            index,
                            ProviderThinkingBlock::Thinking {
                                thinking: initial.clone(),
                                signature,
                            },
                        );
                        out.push(StreamToken::Thinking {
                            content: initial,
                            thinking_block: None,
                        });
                    }
                    Some("redacted_thinking") => {
                        let redacted = block
                            .get("data")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        self.thinking_blocks.insert(
                            index,
                            ProviderThinkingBlock::RedactedThinking { data: redacted },
                        );
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let Some(delta) = data.get("delta").and_then(Value::as_object) else {
                    return out;
                };
                let index = data.get("index").and_then(Value::as_u64).unwrap_or(0);
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        if let Some(text) = delta.get("text").and_then(Value::as_str) {
                            out.push(StreamToken::Text {
                                content: text.to_string(),
                            });
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(partial) = delta.get("partial_json").and_then(Value::as_str) {
                            out.push(StreamToken::ToolUse {
                                tool_name: None,
                                tool_id: None,
                                tool_input_partial: partial.to_string(),
                            });
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(thinking) = delta.get("thinking").and_then(Value::as_str) {
                            if let Some(ProviderThinkingBlock::Thinking { thinking: buf, .. }) =
                                self.thinking_blocks.get_mut(&index)
                            {
                                buf.push_str(thinking);
                            }
                            out.push(StreamToken::Thinking {
                                content: thinking.to_string(),
                                thinking_block: None,
                            });
                        }
                    }
                    Some("signature_delta") => {
                        if let Some(sig) = delta.get("signature").and_then(Value::as_str)
                            && let Some(ProviderThinkingBlock::Thinking { signature, .. }) =
                                self.thinking_blocks.get_mut(&index)
                        {
                            signature.push_str(sig);
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let index = data.get("index").and_then(Value::as_u64).unwrap_or(0);
                if let Some(finished) = self.thinking_blocks.remove(&index) {
                    out.push(StreamToken::Thinking {
                        content: String::new(),
                        thinking_block: Some(finished),
                    });
                }
            }
            "message_stop" => {
                out.push(StreamToken::Done { stop_reason: None });
            }
            _ => {}
        }

        out
    }
}

fn merge_anthropic_usage(usage: &mut Usage, raw: &serde_json::Map<String, Value>) {
    if let Some(v) = raw.get("input_tokens").and_then(Value::as_u64)
        && (v > 0 || usage.input_tokens == 0)
    {
        usage.input_tokens = v;
    }
    if let Some(v) = raw.get("output_tokens").and_then(Value::as_u64)
        && (v > 0 || usage.output_tokens == 0)
    {
        usage.output_tokens = v;
    }
    if let Some(v) = raw
        .get("cache_read_input_tokens")
        .or_else(|| raw.get("cache_read_tokens"))
        .and_then(Value::as_u64)
        && (v > 0 || usage.cache_read_tokens == 0)
    {
        usage.cache_read_tokens = v;
    }
    if let Some(v) = raw
        .get("cache_creation_input_tokens")
        .or_else(|| raw.get("cache_write_tokens"))
        .and_then(Value::as_u64)
        && (v > 0 || usage.cache_write_tokens == 0)
    {
        usage.cache_write_tokens = v;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_thinking_signature_tool_use_and_usage_stream() {
        let blocks = [
            "event: message_start\ndata: {\"message\":{\"usage\":{\"input_tokens\":120,\"cache_read_input_tokens\":30}}}",
            "event: content_block_start\ndata: {\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"step 1\"}}",
            "event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\" -> step 2\"}}",
            "event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig-xyz\"}}",
            "event: content_block_stop\ndata: {\"index\":0}",
            "event: content_block_start\ndata: {\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"tu_1\",\"name\":\"read_file\"}}",
            "event: content_block_delta\ndata: {\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"a.rs\\\"}\"}}",
            "event: message_delta\ndata: {\"usage\":{\"output_tokens\":45}}",
            "event: message_stop\ndata: {}",
        ];

        let mut decoder = SseStreamDecoder::new();
        let mut tokens = Vec::new();
        for raw in blocks {
            let ev = parse_sse_event(raw).unwrap();
            tokens.extend(decoder.process_event(&ev));
        }

        assert!(tokens.iter().any(|t| matches!(
            t,
            StreamToken::Thinking {
                thinking_block: Some(ProviderThinkingBlock::Thinking { thinking, signature }),
                ..
            } if thinking == "step 1 -> step 2" && signature == "sig-xyz"
        )));
        assert!(tokens.iter().any(|t| matches!(
            t,
            StreamToken::Usage { usage } if usage.input_tokens == 120 && usage.output_tokens == 45 && usage.cache_read_tokens == 30
        )));
        assert!(matches!(tokens.last(), Some(StreamToken::Done { .. })));

        // Zero-valued usage payloads must not clobber earlier non-zero counts or emit empty updates
        let mut decoder2 = SseStreamDecoder::new();
        let ev_zero_start = parse_sse_event(
            "event: message_start\ndata: {\"message\":{\"usage\":{\"input_tokens\":0,\"output_tokens\":0}}}",
        )
        .unwrap();
        assert!(decoder2.process_event(&ev_zero_start).is_empty());

        let ev_real_start = parse_sse_event(
            "event: message_start\ndata: {\"message\":{\"usage\":{\"input_tokens\":4000,\"cache_read_input_tokens\":1000}}}",
        )
        .unwrap();
        assert_eq!(decoder2.process_event(&ev_real_start).len(), 1);

        let ev_zero_input_delta = parse_sse_event(
            "event: message_delta\ndata: {\"usage\":{\"input_tokens\":0,\"output_tokens\":60,\"cache_read_input_tokens\":0}}",
        )
        .unwrap();
        let t2 = decoder2.process_event(&ev_zero_input_delta);
        assert!(t2.iter().any(|t| matches!(
            t,
            StreamToken::Usage { usage }
                if usage.input_tokens == 4000
                    && usage.cache_read_tokens == 1000
                    && usage.output_tokens == 60
        )));
    }
}
