//! Execution ownership, parent-child cancellation, deadlines, and reconciliation.
//!
//! 1:1 compatible with `pepsicode/execution/scope.py`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use thiserror::Error;
use uuid::Uuid;

use crate::budget::RequestBudget;
use crate::journal::{ExecutionJournal, JournalError};

#[derive(Debug, Error)]
pub enum ScopeError {
    #[error("Task stopped by user")]
    Cancelled,
    #[error("Task deadline reached")]
    DeadlineReached,
    #[error("Unknown operation set changed; inspect execution_status again")]
    StaleRecoveryRevision,
    #[error("Journal error: {0}")]
    Journal(#[from] JournalError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconcileOutcome {
    Occurred,
    NotOccurred,
    Unknown,
}

/// A local cancellation handle that also observes its parent's stop signal.
#[derive(Clone, Default)]
pub struct CombinedCancellation {
    local: Arc<AtomicBool>,
    parent: Option<Arc<CombinedCancellation>>,
}

impl CombinedCancellation {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn child(parent: Arc<Self>) -> Self {
        Self {
            local: Arc::new(AtomicBool::new(false)),
            parent: Some(parent),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.local.load(Ordering::Acquire) || self.parent.as_ref().is_some_and(|p| p.is_cancelled())
    }

    pub fn cancel(&self) {
        self.local.store(true, Ordering::Release);
    }
}

struct RecoveryState {
    unresolved: BTreeMap<String, Map<String, Value>>,
    revision: u64,
    state: String,
}

/// Shared execution owner for main loop, sub-agents, summaries, and verification.
pub struct ExecutionScope {
    pub cwd: PathBuf,
    pub task_id: String,
    pub parent_task_id: Option<String>,
    pub trace_id: Option<String>,
    pub cancellation: Arc<CombinedCancellation>,
    pub budget: Option<RequestBudget>,
    pub journal: Option<Arc<ExecutionJournal>>,
    pub request_limit: Option<u32>,
    pub requests: AtomicU32,
    pub deadline: Option<Instant>,
    recovery: Mutex<RecoveryState>,
}

impl ExecutionScope {
    pub fn new(
        cwd: impl Into<PathBuf>,
        budget: Option<RequestBudget>,
        journal: Option<Arc<ExecutionJournal>>,
        timeout: Option<Duration>,
    ) -> Self {
        Self {
            cwd: cwd.into(),
            task_id: Uuid::new_v4().simple().to_string(),
            parent_task_id: None,
            trace_id: None,
            cancellation: Arc::new(CombinedCancellation::new()),
            budget,
            journal,
            request_limit: None,
            requests: AtomicU32::new(0),
            deadline: timeout.map(|d| Instant::now() + d),
            recovery: Mutex::new(RecoveryState {
                unresolved: BTreeMap::new(),
                revision: 0,
                state: "running".into(),
            }),
        }
    }

    pub fn child(
        &self,
        cwd: Option<PathBuf>,
        trace_id: Option<String>,
        request_limit: Option<u32>,
    ) -> Self {
        Self {
            cwd: cwd.unwrap_or_else(|| self.cwd.clone()),
            task_id: Uuid::new_v4().simple().to_string(),
            parent_task_id: Some(self.task_id.clone()),
            trace_id,
            cancellation: Arc::new(CombinedCancellation::child(Arc::clone(&self.cancellation))),
            budget: self.budget.clone(),
            journal: self.journal.clone(),
            request_limit,
            requests: AtomicU32::new(0),
            deadline: self.deadline,
            recovery: Mutex::new(RecoveryState {
                unresolved: BTreeMap::new(),
                revision: 0,
                state: "running".into(),
            }),
        }
    }

    pub fn has_unknown(&self) -> bool {
        !self
            .recovery
            .lock()
            .expect("recovery mutex poisoned")
            .unresolved
            .is_empty()
    }

    pub fn recovery_revision(&self) -> u64 {
        self.recovery
            .lock()
            .expect("recovery mutex poisoned")
            .revision
    }

    pub fn check_cancelled(&self) -> Result<(), ScopeError> {
        if self.cancellation.is_cancelled() {
            return Err(ScopeError::Cancelled);
        }
        if let Some(deadline) = self.deadline
            && Instant::now() >= deadline
        {
            self.cancellation.cancel();
            return Err(ScopeError::DeadlineReached);
        }
        Ok(())
    }

    pub fn mark_unknown(&self, call_id: &str, mut details: Map<String, Value>) {
        let mut guard = self.recovery.lock().expect("recovery mutex poisoned");
        let namespaced = if let Some(trace_id) = &self.trace_id {
            details.insert("trace_id".into(), json!(trace_id));
            details.insert("tool_use_id".into(), json!(call_id));
            format!("{trace_id}:{call_id}")
        } else {
            call_id.to_string()
        };
        details.insert("call_id".into(), json!(namespaced));
        details.insert("state".into(), json!("unknown"));
        guard.unresolved.insert(namespaced, details);
        guard.revision += 1;
        guard.state = "unknown".into();
    }

    /// CAS reconciliation of a single unknown call against the expected recovery revision.
    pub fn reconcile(
        &self,
        call_id: &str,
        revision: u64,
        evidence: Value,
        outcome: ReconcileOutcome,
    ) -> Result<(), ScopeError> {
        self.check_cancelled()?;
        let mut guard = self.recovery.lock().expect("recovery mutex poisoned");
        if revision != guard.revision || !guard.unresolved.contains_key(call_id) {
            return Err(ScopeError::StaleRecoveryRevision);
        }
        if outcome != ReconcileOutcome::Unknown {
            let mut payload = Map::new();
            payload.insert("call_id".into(), json!(call_id));
            payload.insert("evidence".into(), evidence);
            self.record("tool/reconciled", payload)?;
            guard.unresolved.remove(call_id);
            guard.revision += 1;
        }
        guard.state = if guard.unresolved.is_empty() {
            "running".into()
        } else {
            "unknown".into()
        };
        Ok(())
    }

    pub fn record(&self, event: &str, mut data: Map<String, Value>) -> Result<(), ScopeError> {
        if let Some(journal) = &self.journal {
            data.insert("task_id".into(), json!(self.task_id));
            data.insert("parent_task_id".into(), json!(self.parent_task_id));
            if let Some(trace_id) = &self.trace_id {
                data.insert("trace_id".into(), json!(trace_id));
                if let Some(cid) = data
                    .get("call_id")
                    .and_then(Value::as_str)
                    .map(String::from)
                {
                    data.insert("tool_use_id".into(), json!(cid));
                    data.insert("call_id".into(), json!(format!("{trace_id}:{cid}")));
                }
            }
            journal.append(event, data)?;
        }
        Ok(())
    }

    pub fn snapshot(&self) -> Value {
        let guard = self.recovery.lock().expect("recovery mutex poisoned");
        let unknown_trace_ids: Vec<String> = guard
            .unresolved
            .values()
            .filter_map(|item| item.get("trace_id").and_then(Value::as_str))
            .map(ToString::to_string)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let state = if guard.unresolved.is_empty() {
            guard.state.as_str()
        } else {
            "unknown"
        };
        json!({
            "task_id": self.task_id,
            "state": state,
            "journal": self.journal.as_ref().map(|j| j.path().display().to_string()),
            "recovery_revision": guard.revision,
            "unknown_trace_ids": unknown_trace_ids,
            "usage_uncertain": self.budget.as_ref().is_some_and(RequestBudget::is_unmetered),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn parent_cancel_propagates_to_child_and_cas_reconcile_enforces_revision() {
        let tmp = TempDir::new().unwrap();
        let journal = Arc::new(ExecutionJournal::new(tmp.path().join("exec.jsonl")));
        let parent = ExecutionScope::new(tmp.path(), None, Some(journal), None);
        let child = parent.child(None, Some("tr-1".into()), Some(5));

        parent.mark_unknown("call-1", Map::new());
        assert!(parent.has_unknown());
        assert_eq!(parent.recovery_revision(), 1);

        // Wrong revision rejected
        let stale = parent.reconcile(
            "call-1",
            0,
            json!({"obs": "o1"}),
            ReconcileOutcome::Occurred,
        );
        assert!(matches!(stale, Err(ScopeError::StaleRecoveryRevision)));

        // Outcome Unknown keeps call blocked
        parent
            .reconcile("call-1", 1, json!({"obs": "o1"}), ReconcileOutcome::Unknown)
            .unwrap();
        assert!(parent.has_unknown());

        // Occurred clears block and bumps revision
        parent
            .reconcile(
                "call-1",
                1,
                json!({"obs": "o1"}),
                ReconcileOutcome::Occurred,
            )
            .unwrap();
        assert!(!parent.has_unknown());
        assert_eq!(parent.recovery_revision(), 2);

        // Parent cancellation propagates to child
        assert!(child.check_cancelled().is_ok());
        parent.cancellation.cancel();
        assert!(matches!(
            child.check_cancelled(),
            Err(ScopeError::Cancelled)
        ));
    }
}
