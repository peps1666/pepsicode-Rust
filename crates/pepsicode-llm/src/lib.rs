//! LLM adapter abstraction, Anthropic HTTP/SSE streaming client, wire encoder,
//! and deterministic offline mock adapter.

pub mod anthropic;
pub mod sse;
pub mod wire;

use std::collections::VecDeque;
use std::sync::Mutex;

use async_trait::async_trait;
use pepsicode_execution::ExecutionScope;
use pepsicode_protocol::{AgentStep, ChatMessage, StreamToken, Usage};
use thiserror::Error;
use tokio::sync::mpsc;

pub use anthropic::{AnthropicConfig, AnthropicModelAdapter};
pub use sse::{SseEvent, SseStreamDecoder, parse_sse_event};
pub use wire::{
    AnthropicRequestOptions, ToolSchema, build_anthropic_request_body, encode_anthropic_messages,
    extract_error_message, is_context_overflow, max_tokens_step_down, messages_url,
};

#[derive(Debug, Error)]
pub enum LlmError {
    #[error("Mock adapter has no scripted responses left")]
    ExhaustedMock,
    #[error("Context overflow: {0}")]
    ContextOverflow(String),
    #[error("Budget error: {0}")]
    Budget(String),
    #[error("Cancelled: {0}")]
    Cancelled(String),
    #[error("Provider error: {0}")]
    Provider(String),
}

pub trait ModelAdapter: Send + Sync {
    fn next_step(&self, messages: &[ChatMessage]) -> Result<AgentStep, LlmError>;
    fn next_stream(&self, messages: &[ChatMessage]) -> Result<Vec<StreamToken>, LlmError>;
}

#[async_trait]
pub trait AsyncModelAdapter: Send + Sync {
    fn model_name(&self) -> &str;
    async fn stream_turn(
        &self,
        scope: &ExecutionScope,
        messages: &[ChatMessage],
        system: Option<&str>,
        tools: &[ToolSchema],
        tx: mpsc::UnboundedSender<StreamToken>,
    ) -> Result<Option<Usage>, LlmError>;
}

/// Deterministic scripted model adapter for offline smoke evals and unit tests.
pub struct MockModelAdapter {
    model: String,
    steps: Mutex<VecDeque<AgentStep>>,
}

impl MockModelAdapter {
    pub fn new(steps: Vec<AgentStep>) -> Self {
        Self {
            model: "mock".into(),
            steps: Mutex::new(steps.into()),
        }
    }

    pub fn push_step(&self, step: AgentStep) {
        self.steps
            .lock()
            .expect("mock mutex poisoned")
            .push_back(step);
    }
}

impl ModelAdapter for MockModelAdapter {
    fn next_step(&self, _messages: &[ChatMessage]) -> Result<AgentStep, LlmError> {
        self.steps
            .lock()
            .expect("mock mutex poisoned")
            .pop_front()
            .ok_or(LlmError::ExhaustedMock)
    }

    fn next_stream(&self, messages: &[ChatMessage]) -> Result<Vec<StreamToken>, LlmError> {
        let step = self.next_step(messages)?;
        let mut tokens = Vec::new();
        for block in step.thinking_blocks {
            tokens.push(StreamToken::Thinking {
                content: String::new(),
                thinking_block: Some(block),
            });
        }
        if !step.content.is_empty() {
            tokens.push(StreamToken::Text {
                content: step.content,
            });
        }
        for call in step.calls {
            tokens.push(StreamToken::ToolUse {
                tool_name: Some(call.tool_name),
                tool_id: Some(call.id),
                tool_input_partial: serde_json::to_string(&call.input).unwrap_or_default(),
            });
        }
        tokens.push(StreamToken::Done {
            stop_reason: step.diagnostics.and_then(|d| d.stop_reason),
        });
        Ok(tokens)
    }
}

#[async_trait]
impl AsyncModelAdapter for MockModelAdapter {
    fn model_name(&self) -> &str {
        &self.model
    }

    async fn stream_turn(
        &self,
        scope: &ExecutionScope,
        messages: &[ChatMessage],
        _system: Option<&str>,
        _tools: &[ToolSchema],
        tx: mpsc::UnboundedSender<StreamToken>,
    ) -> Result<Option<Usage>, LlmError> {
        scope
            .check_cancelled()
            .map_err(|e| LlmError::Cancelled(e.to_string()))?;
        let tokens = self.next_stream(messages)?;
        let usage = Usage {
            input_tokens: 64,
            output_tokens: 32,
            ..Default::default()
        };
        let _ = tx.send(StreamToken::Usage { usage });
        for tok in tokens {
            let _ = tx.send(tok);
        }
        if let Some(budget) = &scope.budget {
            budget.record_usage(&self.model, Some(usage), 1);
        }
        Ok(Some(usage))
    }
}
