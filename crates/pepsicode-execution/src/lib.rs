//! Harness execution boundaries: durable JSONL WAL, shared budget & cancellation
//! scope, versioned atomic filesystem publication, and cross-platform process-tree
//! control (Windows Job Object / POSIX process group).

pub mod budget;
pub mod filesystem;
pub mod journal;
pub mod process;
pub mod scope;
pub mod windows;

pub use budget::{BudgetError, CostTracker, ModelPricing, ModelUsage, RequestBudget};
pub use filesystem::{
    FileSnapshot, FileSystemError, FileSystemService, build_unified_diff, content_version,
};
pub use journal::{ExecutionJournal, JournalError, execution_journal_dir, recover_execution_calls};
pub use process::{ProcessError, ProcessOutput, run_managed_process};
pub use scope::{CombinedCancellation, ExecutionScope, ReconcileOutcome, ScopeError};
pub use windows::{WindowsArgvError, resolve_windows_argv};
