//! Deterministic Hooks v2 engine.
//!
//! PreToolUse hooks execute synchronously and can block before permission checks,
//! can NEVER bypass approvals, and command hooks are unconditionally disabled in Plan mode.

use std::path::Path;
use std::time::Duration;

use pepsicode_execution::{ExecutionScope, run_managed_process};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::permissions::PermissionMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    PreToolUse,
    PostToolUse,
    SessionStart,
    TurnEnd,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookRule {
    pub name: String,
    pub event: HookEvent,
    /// Optional tool name filter (`None` matches all tools).
    #[serde(default)]
    pub tool_match: Option<String>,
    /// Command argv executed for this hook (blocked unconditionally in Plan mode).
    pub argv: Vec<String>,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

fn default_timeout() -> u64 {
    15
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookDecision {
    Allow { extra_context: Option<String> },
    Block { reason: String },
}

#[derive(Debug, Default, Clone)]
pub struct HookEngine {
    rules: Vec<HookRule>,
}

impl HookEngine {
    pub fn new(rules: Vec<HookRule>) -> Self {
        Self { rules }
    }

    pub fn rules(&self) -> &[HookRule] {
        &self.rules
    }

    /// Run synchronous pre-tool hooks. Never grants permission bypass; only allows or blocks.
    pub fn run_pre_tool(
        &self,
        scope: &ExecutionScope,
        mode: PermissionMode,
        tool_name: &str,
        _tool_input: &Value,
        cwd: &Path,
    ) -> HookDecision {
        // Plan mode unconditionally disables command hooks.
        if mode == PermissionMode::Plan {
            return HookDecision::Allow {
                extra_context: None,
            };
        }

        let mut notes = Vec::new();
        for rule in &self.rules {
            if rule.event != HookEvent::PreToolUse {
                continue;
            }
            if let Some(filter) = &rule.tool_match
                && filter != "*"
                && filter != tool_name
            {
                continue;
            }
            match run_managed_process(
                scope,
                &rule.argv,
                cwd,
                None,
                Some(Duration::from_secs(rule.timeout_secs)),
            ) {
                Ok(out) if out.exit_code == 0 => {
                    let trimmed = out.stdout.trim();
                    if !trimmed.is_empty() {
                        notes.push(trimmed.to_string());
                    }
                }
                Ok(out) => {
                    let detail = if !out.stderr.trim().is_empty() {
                        out.stderr.trim().to_string()
                    } else if !out.stdout.trim().is_empty() {
                        out.stdout.trim().to_string()
                    } else {
                        format!(
                            "Hook '{}' blocked tool with exit code {}",
                            rule.name, out.exit_code
                        )
                    };
                    return HookDecision::Block { reason: detail };
                }
                Err(err) => {
                    return HookDecision::Block {
                        reason: format!("Hook '{}' failed: {err}", rule.name),
                    };
                }
            }
        }

        HookDecision::Allow {
            extra_context: if notes.is_empty() {
                None
            } else {
                Some(notes.join("\n"))
            },
        }
    }
}
