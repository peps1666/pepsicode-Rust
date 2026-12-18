//! Sub-agent execution sharing the parent's `ExecutionScope` (budget, cancellation,
//! deadline, and journal with `trace_id` namespacing).

use std::sync::{Arc, Mutex};

use pepsicode_config::ConfigPaths;
use pepsicode_execution::{ExecutionScope, FileSystemService};
use pepsicode_llm::AsyncModelAdapter;
use serde_json::Value;
use uuid::Uuid;

use crate::agent_loop::{AgentLoopError, AgentTurnOptions, TurnOutcome, run_agent_turn_stream};
use crate::context::ContextManager;
use crate::hooks::HookEngine;
use crate::permissions::PermissionManager;
use crate::tools::ToolRegistry;

#[allow(clippy::too_many_arguments)]
pub async fn run_subagent(
    model: &dyn AsyncModelAdapter,
    parent_scope: &ExecutionScope,
    paths: ConfigPaths,
    permissions: &PermissionManager,
    hooks: &HookEngine,
    registry: &ToolRegistry,
    role: &str,
    prompt: &str,
    max_steps: usize,
) -> Result<(String, TurnOutcome), AgentLoopError> {
    let trace_id = format!("sub-{}", &Uuid::new_v4().simple().to_string()[..8]);
    let child_scope = parent_scope.child(None, Some(trace_id.clone()), Some(max_steps as u32));
    // Sub-agents maintain their own FileSystemService read-version view so a child
    // cannot silently overwrite based on the parent's older read observation.
    let child_fs = FileSystemService::new(paths.clone());
    let mut child_ctx = ContextManager::new(paths);
    let child_todos = Arc::new(Mutex::new(Vec::<Value>::new()));
    let mut child_messages = Vec::new();
    let scoped_prompt = format!("[Sub-agent role: {role}]\n{prompt}");
    let opts = AgentTurnOptions {
        max_steps,
        repeat_tool_limit: 6,
    };

    let outcome = run_agent_turn_stream(
        model,
        &child_scope,
        &child_fs,
        permissions,
        hooks,
        &mut child_ctx,
        registry,
        &child_todos,
        &mut child_messages,
        &scoped_prompt,
        &opts,
        |_| {},
    )
    .await?;

    Ok((trace_id, outcome))
}
