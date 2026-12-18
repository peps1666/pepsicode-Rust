//! Context management: Plan/Build system prompts, bounded tool output spillover
//! to `~/.pepsi-code/tool-results/`, and non-destructive context compaction.

use std::path::Path;

use pepsicode_config::{ConfigPaths, atomic_write_bytes};
use pepsicode_protocol::{ChatMessage, ChatRole};
use uuid::Uuid;

use crate::permissions::{AccessMode, PermissionMode};

pub const DEFAULT_MAX_TOOL_OUTPUT_CHARS: usize = 16_000;
pub const DEFAULT_CONTEXT_CHAR_BUDGET: usize = 320_000;

/// Build mode-aware system instructions refreshed before each model request.
pub fn build_system_prompt(
    workspace: &Path,
    mode: PermissionMode,
    access_mode: AccessMode,
    plan_file: Option<&Path>,
) -> String {
    let mut sections = vec![
        "You are PepsiCode, a local software engineering agent running on the Rust native core."
            .to_string(),
        format!("Workspace root: {}", workspace.display()),
        format!(
            "Current permission mode: {} (access mode: {}).",
            mode.as_str(),
            access_mode.as_str()
        ),
        "Principles: inspect before editing; keep tool outputs concise; verify changes with real tests; never fabricate test results.".to_string(),
    ];

    match mode {
        PermissionMode::Plan => {
            let plan_hint = plan_file
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "(no plan file set)".into());
            sections.push(format!(
                "PLAN MODE ACTIVE: You may only inspect the workspace and edit the active plan file ({plan_hint}). \
                 Normal file modifications and process execution are enforced-disabled by the execution boundary. \
                 Call `exit_plan_mode` when your plan is ready for approval."
            ));
        }
        PermissionMode::Default => {
            sections.push(
                "BUILD MODE ACTIVE: Execute scoped, verifiable edits and commands within your active permissions."
                    .to_string(),
            );
        }
    }

    sections.join("\n\n")
}

pub struct ContextManager {
    paths: ConfigPaths,
    max_tool_output_chars: usize,
    context_char_budget: usize,
    archived_batches: Vec<Vec<ChatMessage>>,
}

impl ContextManager {
    pub fn new(paths: ConfigPaths) -> Self {
        Self {
            paths,
            max_tool_output_chars: DEFAULT_MAX_TOOL_OUTPUT_CHARS,
            context_char_budget: DEFAULT_CONTEXT_CHAR_BUDGET,
            archived_batches: Vec::new(),
        }
    }

    /// Bound large tool output before returning it to the model, spilling the full
    /// payload to an artifact file under `~/.pepsi-code/tool-results/`.
    pub fn bound_tool_output(&self, tool_name: &str, content: &str) -> String {
        let char_count = content.chars().count();
        if char_count <= self.max_tool_output_chars {
            return content.to_string();
        }
        let artifact_id = Uuid::new_v4().simple().to_string();
        let artifact_path = self
            .paths
            .pepsi_code_dir
            .join("tool-results")
            .join(format!("{tool_name}-{artifact_id}.txt"));
        let saved_note = match atomic_write_bytes(&artifact_path, content.as_bytes(), false) {
            Ok(()) => format!("Full output saved to {}", artifact_path.display()),
            Err(_) => "Full output could not be spilled to disk".to_string(),
        };

        let head_len = self.max_tool_output_chars / 2;
        let tail_len = self.max_tool_output_chars / 4;
        let head: String = content.chars().take(head_len).collect();
        let tail: String = content
            .chars()
            .rev()
            .take(tail_len)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        format!("{head}\n\n... [truncated {char_count} chars; {saved_note}] ...\n\n{tail}")
    }

    pub fn estimate_chars(messages: &[ChatMessage]) -> usize {
        messages
            .iter()
            .map(|m| m.content.as_deref().map_or(0, str::len))
            .sum()
    }

    /// Non-destructive compaction: archives older messages and replaces them with a
    /// structured summary marker while keeping the most recent messages intact.
    pub fn compact_if_needed(&mut self, messages: &mut Vec<ChatMessage>) -> bool {
        if Self::estimate_chars(messages) <= self.context_char_budget || messages.len() <= 8 {
            return false;
        }
        let split_at = messages.len().saturating_sub(6);
        let archived: Vec<ChatMessage> = messages.drain(..split_at).collect();
        let archived_count = archived.len();
        self.archived_batches.push(archived);

        let summary_msg = ChatMessage {
            role: Some(ChatRole::User),
            internal: Some(true),
            content: Some(format!(
                "[Context compacted: {archived_count} earlier messages archived (batch #{}). Continue from the recent conversation below.]",
                self.archived_batches.len()
            )),
            ..Default::default()
        };
        messages.insert(0, summary_msg);
        true
    }

    pub fn archived_count(&self) -> usize {
        self.archived_batches.iter().map(Vec::len).sum()
    }
}
