//! Real async streaming Anthropic Messages adapter using `reqwest` + `rustls-tls`.
//!
//! Enforces `ExecutionScope` cancellation, `RequestBudget` accounting, retry with
//! backoff on transient 429/5xx errors, max_tokens step-down on 400 upper bounds,
//! and logs `model/prepared` WITHOUT authentication headers.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use pepsicode_config::{AuthType, RuntimeConfig};
use pepsicode_execution::ExecutionScope;
use pepsicode_protocol::{ChatMessage, StreamToken, Usage};
use reqwest::Client;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use crate::sse::{SseStreamDecoder, parse_sse_event};
use crate::wire::{
    AnthropicRequestOptions, ToolSchema, build_anthropic_request_body, extract_error_message,
    is_context_overflow, max_tokens_step_down, messages_url,
};
use crate::{AsyncModelAdapter, LlmError};

#[derive(Debug, Clone)]
pub struct AnthropicConfig {
    pub base_url: String,
    pub model: String,
    pub auth_type: AuthType,
    pub api_key: Option<String>,
    pub auth_token: Option<String>,
    pub max_output_tokens: u32,
    pub reasoning_effort: String,
    pub prompt_caching: bool,
    pub max_retries: u32,
    pub request_timeout: Duration,
}

impl AnthropicConfig {
    pub fn new(base_url: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            model: model.into(),
            auth_type: AuthType::ApiKey,
            api_key: None,
            auth_token: None,
            max_output_tokens: 16384,
            reasoning_effort: "default".into(),
            prompt_caching: false,
            max_retries: 3,
            request_timeout: Duration::from_secs(120),
        }
    }

    pub fn from_runtime_config(cfg: &RuntimeConfig) -> Self {
        Self {
            base_url: cfg.base_url.clone(),
            model: cfg.model.clone(),
            auth_type: cfg.auth_type,
            api_key: cfg.api_key.clone(),
            auth_token: cfg.auth_token.clone(),
            max_output_tokens: cfg.max_output_tokens.unwrap_or(16384),
            reasoning_effort: cfg.reasoning_effort.clone(),
            prompt_caching: cfg.prompt_caching,
            max_retries: 3,
            request_timeout: Duration::from_secs(120),
        }
    }
}

pub struct AnthropicModelAdapter {
    client: Client,
    config: AnthropicConfig,
}

impl AnthropicModelAdapter {
    pub fn new(config: AnthropicConfig) -> Result<Self, LlmError> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .timeout(config.request_timeout)
            .build()
            .map_err(|e| LlmError::Provider(e.to_string()))?;
        Ok(Self { client, config })
    }

    pub fn config(&self) -> &AnthropicConfig {
        &self.config
    }
}

#[async_trait]
impl AsyncModelAdapter for AnthropicModelAdapter {
    fn model_name(&self) -> &str {
        &self.config.model
    }

    async fn stream_turn(
        &self,
        scope: &ExecutionScope,
        messages: &[ChatMessage],
        system: Option<&str>,
        tools: &[ToolSchema],
        tx: mpsc::UnboundedSender<StreamToken>,
    ) -> Result<Option<Usage>, LlmError> {
        let endpoint = messages_url(&self.config.base_url);
        let mut max_tokens = self.config.max_output_tokens;
        let mut attempt = 0u32;

        loop {
            scope
                .check_cancelled()
                .map_err(|e| LlmError::Cancelled(e.to_string()))?;

            let opts = AnthropicRequestOptions {
                model: self.config.model.clone(),
                max_tokens,
                system: system.map(ToString::to_string),
                tools: tools.to_vec(),
                stream: true,
                reasoning_effort: self.config.reasoning_effort.clone(),
                prompt_caching: self.config.prompt_caching,
            };
            let body = build_anthropic_request_body(messages, &opts);

            // Reserve request budget (serializes when a USD cap is configured).
            let child_quota = scope.request_limit.map(|lim| {
                (
                    scope.requests.load(std::sync::atomic::Ordering::Acquire),
                    lim,
                )
            });
            let _permit = if let Some(budget) = &scope.budget {
                Some(
                    budget
                        .reserve_request(
                            scope.parent_task_id.is_some(),
                            child_quota,
                            &self.config.model,
                            &body,
                            u64::from(max_tokens),
                        )
                        .map_err(|e| LlmError::Budget(e.to_string()))?,
                )
            } else {
                None
            };
            scope
                .requests
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);

            // Log `model/prepared` strictly WITHOUT auth headers (harness boundary invariant).
            let mut prepared = Map::new();
            prepared.insert("endpoint".into(), json!(endpoint));
            prepared.insert("model".into(), json!(self.config.model));
            prepared.insert("body".into(), body.clone());
            let _ = scope.record("model/prepared", prepared);

            let started = Instant::now();
            let mut req = self
                .client
                .post(&endpoint)
                .header("content-type", "application/json")
                .header("anthropic-version", "2023-06-01")
                .json(&body);

            match self.config.auth_type {
                AuthType::ApiKey => {
                    if let Some(secret) = self
                        .config
                        .api_key
                        .as_deref()
                        .or(self.config.auth_token.as_deref())
                    {
                        req = req.header("x-api-key", secret);
                    }
                }
                AuthType::Bearer => {
                    if let Some(secret) = self
                        .config
                        .auth_token
                        .as_deref()
                        .or(self.config.api_key.as_deref())
                    {
                        req = req.header("authorization", format!("Bearer {secret}"));
                    }
                }
            }

            let response = match req.send().await {
                Ok(resp) => resp,
                Err(err) => {
                    if attempt < self.config.max_retries {
                        attempt += 1;
                        let delay_ms = 500u64 * (1u64 << (attempt - 1).min(4));
                        let _ = tx.send(StreamToken::Retry {
                            retry: json!({
                                "attempt": attempt,
                                "delay_ms": delay_ms,
                                "reason": err.to_string(),
                            }),
                        });
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        continue;
                    }
                    return Err(LlmError::Provider(err.to_string()));
                }
            };

            let status = response.status().as_u16();
            if !response.status().is_success() {
                let raw_text = response.text().await.unwrap_or_default();
                let parsed: Value = serde_json::from_str(&raw_text)
                    .unwrap_or_else(|_| json!({"error": {"message": raw_text}}));

                if let Some(lower) = max_tokens_step_down(&parsed, status, max_tokens) {
                    max_tokens = lower;
                    continue;
                }
                if is_context_overflow(&parsed, status) {
                    return Err(LlmError::ContextOverflow(extract_error_message(
                        &parsed, status,
                    )));
                }
                if (status == 429 || status >= 500) && attempt < self.config.max_retries {
                    attempt += 1;
                    let delay_ms = 750u64 * (1u64 << (attempt - 1).min(4));
                    let _ = tx.send(StreamToken::Retry {
                        retry: json!({
                            "attempt": attempt,
                            "status": status,
                            "delay_ms": delay_ms,
                            "reason": extract_error_message(&parsed, status),
                        }),
                    });
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    continue;
                }
                return Err(LlmError::Provider(extract_error_message(&parsed, status)));
            }

            let mut byte_stream = response.bytes_stream();
            let mut buffer = String::new();
            let mut decoder = SseStreamDecoder::new();
            let mut latest_usage: Option<Usage> = None;

            while let Some(chunk_res) = byte_stream.next().await {
                scope
                    .check_cancelled()
                    .map_err(|e| LlmError::Cancelled(e.to_string()))?;
                let bytes = chunk_res.map_err(|e| LlmError::Provider(e.to_string()))?;
                buffer.push_str(&String::from_utf8_lossy(&bytes));
                let normalized = buffer.replace("\r\n", "\n");
                buffer = normalized;

                while let Some(pos) = buffer.find("\n\n") {
                    let block = buffer[..pos].to_string();
                    buffer.drain(..pos + 2);
                    if let Some(ev) = parse_sse_event(&block) {
                        for tok in decoder.process_event(&ev) {
                            if let StreamToken::Usage { usage } = tok {
                                latest_usage = Some(usage);
                            }
                            let _ = tx.send(tok);
                        }
                    }
                }
            }

            if !buffer.trim().is_empty()
                && let Some(ev) = parse_sse_event(&buffer)
            {
                for tok in decoder.process_event(&ev) {
                    if let StreamToken::Usage { usage } = tok {
                        latest_usage = Some(usage);
                    }
                    let _ = tx.send(tok);
                }
            }

            let duration_ms = started.elapsed().as_millis() as u64;
            if let Some(budget) = &scope.budget {
                budget.record_usage(&self.config.model, latest_usage, duration_ms);
            }
            let mut settled = Map::new();
            settled.insert("model".into(), json!(self.config.model));
            settled.insert("duration_ms".into(), json!(duration_ms));
            settled.insert("usage".into(), json!(latest_usage));
            let _ = scope.record("model/settled", settled);

            return Ok(latest_usage);
        }
    }
}
