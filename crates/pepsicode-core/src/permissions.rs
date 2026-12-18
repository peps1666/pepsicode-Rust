//! Unified approval, access mode, and Plan-mode boundary control.
//!
//! Enforces the core invariants from `docs/architecture/harness-boundaries.md`:
//! - Plan mode blocks all file mutations except the active plan file, and blocks all processes.
//! - ReadOnly mode blocks all file mutations and processes.
//! - Explicit `deny` rules always win even under `FullAccess`.
//! - `allow_once` never caches into session grants.
//! - `allow_task` binds strictly to `(task_id, mode, workspace, signature)`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    Default,
    Plan,
}

impl PermissionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Plan => "plan",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessMode {
    Auto,
    Ask,
    FullAccess,
    ReadOnly,
}

impl AccessMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "auto" | "trust_commands" => Ok(Self::Auto),
            "ask" | "default" => Ok(Self::Ask),
            "full_access" | "full-access" => Ok(Self::FullAccess),
            "read_only" | "read-only" => Ok(Self::ReadOnly),
            other => Err(format!("Unsupported access mode: {other}")),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Ask => "ask",
            Self::FullAccess => "full_access",
            Self::ReadOnly => "read_only",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    Edit,
    Command,
    External,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    AllowOnce,
    AllowSession,
    AllowTask,
    Deny,
}

impl ApprovalDecision {
    pub fn parse(raw: &str) -> Self {
        match raw.trim() {
            "allow" | "allow_once" | "once" => Self::AllowOnce,
            "allow_session" | "always" | "session" => Self::AllowSession,
            "allow_task" | "task" => Self::AllowTask,
            _ => Self::Deny,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub id: String,
    pub kind: ApprovalKind,
    pub tool_name: String,
    pub target: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalOutcome {
    pub allowed: bool,
    pub decision: ApprovalDecision,
    pub reason: Option<String>,
}

impl ApprovalOutcome {
    pub fn allow(decision: ApprovalDecision) -> Self {
        Self {
            allowed: true,
            decision,
            reason: None,
        }
    }

    pub fn deny(reason: impl Into<String>) -> Self {
        Self {
            allowed: false,
            decision: ApprovalDecision::Deny,
            reason: Some(reason.into()),
        }
    }
}

#[async_trait]
pub trait ApprovalBackend: Send + Sync {
    async fn prompt(&self, request: ApprovalRequest) -> ApprovalDecision;
}

/// Non-interactive backend for trusted local tests / automated smoke runs.
pub struct AutoApproveBackend;

#[async_trait]
impl ApprovalBackend for AutoApproveBackend {
    async fn prompt(&self, _request: ApprovalRequest) -> ApprovalDecision {
        ApprovalDecision::AllowOnce
    }
}

/// Non-interactive fail-closed backend when no approval UI is connected.
pub struct DenyAllBackend;

#[async_trait]
impl ApprovalBackend for DenyAllBackend {
    async fn prompt(&self, _request: ApprovalRequest) -> ApprovalDecision {
        ApprovalDecision::Deny
    }
}

struct PermissionState {
    mode: PermissionMode,
    previous_mode: PermissionMode,
    access_mode: AccessMode,
    plan_file_path: Option<PathBuf>,
    denied_patterns: BTreeSet<String>,
    session_grants: BTreeSet<String>,
    task_grants: BTreeSet<(String, String, String)>,
}

/// Thread-safe permission and Plan-mode boundary manager shared across a session.
pub struct PermissionManager {
    workspace_root: PathBuf,
    backend: Mutex<Arc<dyn ApprovalBackend>>,
    state: Mutex<PermissionState>,
}

impl PermissionManager {
    pub fn new(workspace_root: impl Into<PathBuf>, backend: Arc<dyn ApprovalBackend>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            backend: Mutex::new(backend),
            state: Mutex::new(PermissionState {
                mode: PermissionMode::Default,
                previous_mode: PermissionMode::Default,
                access_mode: AccessMode::Auto,
                plan_file_path: None,
                denied_patterns: BTreeSet::new(),
                session_grants: BTreeSet::new(),
                task_grants: BTreeSet::new(),
            }),
        }
    }

    pub fn set_backend(&self, backend: Arc<dyn ApprovalBackend>) {
        *self.backend.lock().expect("backend lock poisoned") = backend;
    }

    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    pub fn mode(&self) -> PermissionMode {
        self.state.lock().expect("state lock poisoned").mode
    }

    pub fn access_mode(&self) -> AccessMode {
        self.state.lock().expect("state lock poisoned").access_mode
    }

    pub fn plan_file_path(&self) -> Option<PathBuf> {
        self.state
            .lock()
            .expect("state lock poisoned")
            .plan_file_path
            .clone()
    }

    pub fn set_access_mode(&self, mode: AccessMode) {
        let mut st = self.state.lock().expect("state lock poisoned");
        st.access_mode = mode;
        st.task_grants.clear();
    }

    pub fn add_deny_rule(&self, pattern: impl Into<String>) {
        let mut st = self.state.lock().expect("state lock poisoned");
        st.denied_patterns.insert(pattern.into());
        // A later denial overrides any previous task/session grant.
        st.task_grants.clear();
    }

    pub fn enter_plan_mode(&self, plan_file: PathBuf) {
        let mut st = self.state.lock().expect("state lock poisoned");
        if st.mode != PermissionMode::Plan {
            st.previous_mode = st.mode;
        }
        st.mode = PermissionMode::Plan;
        st.plan_file_path = Some(plan_file);
        st.task_grants.clear();
    }

    pub fn exit_plan_mode(&self) {
        let mut st = self.state.lock().expect("state lock poisoned");
        st.mode = st.previous_mode;
        st.task_grants.clear();
    }

    pub fn summary(&self) -> Vec<String> {
        let st = self.state.lock().expect("state lock poisoned");
        st.session_grants.iter().cloned().collect()
    }

    /// Check permission before performing a file write/edit/delete.
    pub async fn check_edit(
        &self,
        tool_name: &str,
        target: &Path,
        summary: &str,
        diff: Option<String>,
        task_id: &str,
    ) -> ApprovalOutcome {
        let (mode, access, plan_file, denied, granted) = {
            let st = self.state.lock().expect("state lock poisoned");
            let target_str = target.display().to_string();
            let denied = st
                .denied_patterns
                .iter()
                .any(|p| target_str.contains(p.as_str()));
            let key = format!("edit:{target_str}");
            let granted = st.session_grants.contains(&key)
                || st.task_grants.contains(&(
                    task_id.to_string(),
                    st.mode.as_str().to_string(),
                    key,
                ));
            (
                st.mode,
                st.access_mode,
                st.plan_file_path.clone(),
                denied,
                granted,
            )
        };

        if denied {
            return ApprovalOutcome::deny(format!("Path denied by policy: {}", target.display()));
        }
        if access == AccessMode::ReadOnly {
            return ApprovalOutcome::deny("File modification is disabled in read-only mode");
        }
        if mode == PermissionMode::Plan {
            let allowed_plan = plan_file.as_ref().is_some_and(|pf| same_path(pf, target));
            if !allowed_plan {
                return ApprovalOutcome::deny(
                    "Plan mode only permits editing the active plan file",
                );
            }
            return ApprovalOutcome::allow(ApprovalDecision::AllowOnce);
        }

        if access == AccessMode::FullAccess
            || (access == AccessMode::Auto && is_inside_workspace(&self.workspace_root, target))
        {
            return ApprovalOutcome::allow(ApprovalDecision::AllowOnce);
        }
        if granted {
            return ApprovalOutcome::allow(ApprovalDecision::AllowSession);
        }

        let backend = Arc::clone(&self.backend.lock().expect("backend lock poisoned"));
        let decision = backend
            .prompt(ApprovalRequest {
                id: Uuid::new_v4().simple().to_string(),
                kind: ApprovalKind::Edit,
                tool_name: tool_name.into(),
                target: target.display().to_string(),
                summary: summary.into(),
                diff,
                trace_id: None,
            })
            .await;

        self.record_decision(
            decision,
            task_id,
            mode,
            format!("edit:{}", target.display()),
        )
    }

    /// Check permission before executing any local process.
    pub async fn check_command(
        &self,
        argv: &[String],
        cwd: &Path,
        task_id: &str,
    ) -> ApprovalOutcome {
        let signature = argv.join(" ");
        let (mode, access, denied, granted) = {
            let st = self.state.lock().expect("state lock poisoned");
            let denied = st
                .denied_patterns
                .iter()
                .any(|p| signature.contains(p.as_str()));
            let key = format!("cmd:{}::{}", cwd.display(), signature);
            let granted = st.session_grants.contains(&key)
                || st.task_grants.contains(&(
                    task_id.to_string(),
                    st.mode.as_str().to_string(),
                    key,
                ));
            (st.mode, st.access_mode, denied, granted)
        };

        if denied {
            return ApprovalOutcome::deny(format!("Command denied by policy: {signature}"));
        }
        if mode == PermissionMode::Plan {
            return ApprovalOutcome::deny("Process execution is disabled in Plan mode");
        }
        if access == AccessMode::ReadOnly {
            return ApprovalOutcome::deny("Process execution is disabled in read-only mode");
        }

        let dangerous = is_dangerous_command(&signature);
        if access == AccessMode::FullAccess && !dangerous {
            return ApprovalOutcome::allow(ApprovalDecision::AllowOnce);
        }
        if granted && !dangerous {
            return ApprovalOutcome::allow(ApprovalDecision::AllowSession);
        }

        let backend = Arc::clone(&self.backend.lock().expect("backend lock poisoned"));
        let decision = backend
            .prompt(ApprovalRequest {
                id: Uuid::new_v4().simple().to_string(),
                kind: ApprovalKind::Command,
                tool_name: "run_command".into(),
                target: signature.clone(),
                summary: if dangerous {
                    format!("DANGEROUS command in {}: {signature}", cwd.display())
                } else {
                    format!("Run command in {}: {signature}", cwd.display())
                },
                diff: None,
                trace_id: None,
            })
            .await;

        self.record_decision(
            decision,
            task_id,
            mode,
            format!("cmd:{}::{}", cwd.display(), signature),
        )
    }

    /// Check permission before invoking an external service or non-read-only MCP tool.
    pub async fn check_external(&self, request: ApprovalRequest) -> ApprovalOutcome {
        let (mode, access) = {
            let st = self.state.lock().expect("state lock poisoned");
            (st.mode, st.access_mode)
        };
        if mode == PermissionMode::Plan {
            return ApprovalOutcome::deny("External mutating calls are disabled in Plan mode");
        }
        if access == AccessMode::ReadOnly {
            return ApprovalOutcome::deny("External mutating calls are disabled in read-only mode");
        }
        if access == AccessMode::FullAccess {
            return ApprovalOutcome::allow(ApprovalDecision::AllowOnce);
        }
        let backend = Arc::clone(&self.backend.lock().expect("backend lock poisoned"));
        let decision = backend.prompt(request).await;
        match decision {
            ApprovalDecision::Deny => ApprovalOutcome::deny("Denied by user approval"),
            other => ApprovalOutcome::allow(other),
        }
    }

    fn record_decision(
        &self,
        decision: ApprovalDecision,
        task_id: &str,
        mode: PermissionMode,
        key: String,
    ) -> ApprovalOutcome {
        match decision {
            ApprovalDecision::AllowOnce => ApprovalOutcome::allow(ApprovalDecision::AllowOnce),
            ApprovalDecision::AllowSession => {
                let mut st = self.state.lock().expect("state lock poisoned");
                st.session_grants.insert(key);
                ApprovalOutcome::allow(ApprovalDecision::AllowSession)
            }
            ApprovalDecision::AllowTask => {
                let mut st = self.state.lock().expect("state lock poisoned");
                st.task_grants
                    .insert((task_id.to_string(), mode.as_str().to_string(), key));
                ApprovalOutcome::allow(ApprovalDecision::AllowTask)
            }
            ApprovalDecision::Deny => ApprovalOutcome::deny("Denied by user approval"),
        }
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    let ca = std::fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let cb = std::fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    #[cfg(windows)]
    {
        ca.to_string_lossy()
            .eq_ignore_ascii_case(&cb.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        ca == cb
    }
}

fn is_inside_workspace(workspace: &Path, target: &Path) -> bool {
    let ws = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let tgt = std::fs::canonicalize(target).unwrap_or_else(|_| target.to_path_buf());
    tgt.starts_with(&ws)
}

pub fn is_dangerous_command(cmd: &str) -> bool {
    let lower = cmd.to_ascii_lowercase();
    let needles = [
        "rm -rf /",
        "rm -rf ~",
        "git push --force",
        "git push -f",
        "git reset --hard",
        "format ",
        "mkfs",
        "dd if=",
        "shutdown",
        "reboot",
        "del /s /q c:\\",
    ];
    needles.iter().any(|n| lower.contains(n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn plan_mode_allows_only_plan_file_and_blocks_commands() {
        let tmp = TempDir::new().unwrap();
        let pm = PermissionManager::new(tmp.path(), Arc::new(AutoApproveBackend));
        let plan_file = tmp.path().join("plan.md");
        let code_file = tmp.path().join("main.rs");
        pm.enter_plan_mode(plan_file.clone());

        assert!(
            pm.check_edit("write_file", &plan_file, "plan", None, "t1")
                .await
                .allowed
        );
        assert!(
            !pm.check_edit("write_file", &code_file, "code", None, "t1")
                .await
                .allowed
        );
        assert!(
            !pm.check_command(&["echo".into(), "hi".into()], tmp.path(), "t1")
                .await
                .allowed
        );
    }

    #[tokio::test]
    async fn deny_rule_overrides_full_access() {
        let tmp = TempDir::new().unwrap();
        let pm = PermissionManager::new(tmp.path(), Arc::new(AutoApproveBackend));
        pm.set_access_mode(AccessMode::FullAccess);
        pm.add_deny_rule(".env");
        let secret = tmp.path().join(".env");
        assert!(
            !pm.check_edit("write_file", &secret, "edit", None, "t1")
                .await
                .allowed
        );
    }
}
