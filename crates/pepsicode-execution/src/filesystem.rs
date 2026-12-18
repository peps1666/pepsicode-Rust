//! Checked, versioned atomic file publication shared by all editing tools.
//!
//! 1:1 aligned with `pepsicode/execution/filesystem.py` and `docs/architecture/harness-boundaries.md`.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use pepsicode_config::{ConfigPaths, atomic_write_bytes};
use serde_json::{Map, json};
use sha2::{Digest, Sha256};
use similar::TextDiff;
use thiserror::Error;

use crate::journal::{canonicalize_best_effort, normcase_path_string};
use crate::scope::{ExecutionScope, ScopeError};

#[derive(Debug, Error)]
pub enum FileSystemError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Execution scope error: {0}")]
    Scope(#[from] ScopeError),
    #[error("Reconcile unknown operations before further writes")]
    BlockedByUnknownEffect,
    #[error("Execution journals are owned by the harness and cannot be edited by tools")]
    ReservedJournalPath,
    #[error("File changed since it was read: {0}; read it again before editing")]
    StaleFile(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSnapshot {
    pub path: PathBuf,
    pub content: Option<Vec<u8>>,
    pub version: String,
}

impl FileSnapshot {
    pub fn text(&self) -> Result<String, std::string::FromUtf8Error> {
        let bytes = self.content.as_deref().unwrap_or(&[]);
        let raw = String::from_utf8(bytes.to_vec())?;
        Ok(raw.replace("\r\n", "\n").replace('\r', "\n"))
    }
}

pub fn content_version(content: Option<&[u8]>) -> String {
    match content {
        None => "missing".to_string(),
        Some(bytes) => {
            let mut hasher = Sha256::new();
            hasher.update(bytes);
            format!("{:x}", hasher.finalize())
        }
    }
}

pub fn build_unified_diff(file_path: &str, before: &str, after: &str) -> String {
    if before == after {
        return format!("(no changes for {file_path})");
    }
    TextDiff::from_lines(before, after)
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{file_path}"), &format!("b/{file_path}"))
        .to_string()
        .trim_end()
        .to_string()
}

/// Owns per-target OS lock coordination and per-scope observed file versions.
pub struct FileSystemService {
    paths: ConfigPaths,
    observed: Mutex<HashMap<String, String>>,
}

impl FileSystemService {
    pub fn new(paths: ConfigPaths) -> Self {
        Self {
            paths,
            observed: Mutex::new(HashMap::new()),
        }
    }

    fn resolve_target(
        &self,
        scope: &ExecutionScope,
        path: &Path,
        mutating: bool,
    ) -> Result<PathBuf, FileSystemError> {
        scope.check_cancelled()?;
        if mutating && scope.has_unknown() {
            return Err(FileSystemError::BlockedByUnknownEffect);
        }

        let joined = if path.is_absolute() {
            path.to_path_buf()
        } else {
            scope.cwd.join(path)
        };
        let target = if joined.exists() {
            canonicalize_best_effort(&joined)
        } else if let Some(parent) = joined.parent() {
            if parent.exists() {
                canonicalize_best_effort(parent).join(joined.file_name().unwrap_or_default())
            } else {
                joined
            }
        } else {
            joined
        };

        if mutating {
            let local_reserved =
                normcase_path_string(&scope.cwd.join(".pepsi-code").join("executions"));
            let global_reserved = normcase_path_string(&self.paths.executions_dir());
            let target_norm = normcase_path_string(&target);

            if is_same_or_under(&target_norm, &local_reserved)
                || is_same_or_under(&target_norm, &global_reserved)
            {
                return Err(FileSystemError::ReservedJournalPath);
            }
        }

        Ok(target)
    }

    /// Capture a versioned snapshot and record the observed version for CAS edit checks.
    pub fn snapshot(
        &self,
        scope: &ExecutionScope,
        path: &Path,
    ) -> Result<FileSnapshot, FileSystemError> {
        let target = self.resolve_target(scope, path, false)?;
        let content = if target.exists() {
            Some(fs::read(&target)?)
        } else {
            None
        };
        let version = content_version(content.as_deref());
        let key = normcase_path_string(&target);
        self.observed
            .lock()
            .expect("observed mutex poisoned")
            .insert(key, version.clone());

        Ok(FileSnapshot {
            path: target,
            content,
            version,
        })
    }

    /// Acquire cross-process exclusive OS lock for the physical target path,
    /// verify the observed read version has not drifted, journal `file/prepared`,
    /// atomically publish with `sync_all`, update observed version, and journal `file/committed`.
    pub fn write_atomic(
        &self,
        scope: &ExecutionScope,
        path: &Path,
        new_content: &[u8],
    ) -> Result<FileSnapshot, FileSystemError> {
        let target = self.resolve_target(scope, path, true)?;
        let _os_lock = acquire_target_os_lock(&target)?;

        let key = normcase_path_string(&target);
        let expected_version = self
            .observed
            .lock()
            .expect("observed mutex poisoned")
            .get(&key)
            .cloned();

        let current = if target.exists() {
            Some(fs::read(&target)?)
        } else {
            None
        };
        let current_version = content_version(current.as_deref());
        if let Some(expected) = expected_version
            && expected != current_version
        {
            return Err(FileSystemError::StaleFile(target));
        }

        let new_version = content_version(Some(new_content));
        let mut prepared = Map::new();
        prepared.insert("path".into(), json!(target.display().to_string()));
        prepared.insert("before_version".into(), json!(current_version));
        prepared.insert("after_version".into(), json!(new_version));
        scope.record("file/prepared", prepared)?;

        atomic_write_bytes(&target, new_content, true)?;

        self.observed
            .lock()
            .expect("observed mutex poisoned")
            .insert(key, new_version.clone());

        let mut committed = Map::new();
        committed.insert("path".into(), json!(target.display().to_string()));
        committed.insert("version".into(), json!(new_version));
        scope.record("file/committed", committed)?;

        Ok(FileSnapshot {
            path: target,
            content: Some(new_content.to_vec()),
            version: new_version,
        })
    }
}

fn is_same_or_under(target_norm: &str, reserved_norm: &str) -> bool {
    if target_norm == reserved_norm {
        return true;
    }
    #[cfg(windows)]
    let sep = '\\';
    #[cfg(not(windows))]
    let sep = '/';

    target_norm
        .strip_prefix(reserved_norm)
        .is_some_and(|rest| rest.starts_with(sep))
}

struct TargetOsLock {
    file: File,
}

impl Drop for TargetOsLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn acquire_target_os_lock(target: &Path) -> Result<TargetOsLock, std::io::Error> {
    let lock_root = std::env::temp_dir().join("pepsicode-file-locks");
    fs::create_dir_all(&lock_root)?;
    let mut hasher = Sha256::new();
    hasher.update(normcase_path_string(target).as_bytes());
    let lock_path = lock_root.join(format!("{:x}.lock", hasher.finalize()));

    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path)?;
    if file.metadata()?.len() == 0 {
        file.write_all(b"0")?;
    }
    file.lock()?;
    Ok(TargetOsLock { file })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tempfile::TempDir;

    use crate::journal::ExecutionJournal;

    #[test]
    fn detects_stale_external_modification_and_blocks_journal_edits() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_home(tmp.path().join("home"));
        let cwd = tmp.path().join("ws");
        fs::create_dir_all(&cwd).unwrap();

        let journal = Arc::new(ExecutionJournal::new(
            paths.executions_dir().join("j.jsonl"),
        ));
        let scope = ExecutionScope::new(&cwd, None, Some(journal), None);
        let fs_svc = FileSystemService::new(paths.clone());

        let file_path = cwd.join("hello.txt");
        fs::write(&file_path, "v1").unwrap();

        let snap = fs_svc.snapshot(&scope, &file_path).unwrap();
        assert_eq!(snap.text().unwrap(), "v1");

        // External write invalidates read version
        fs::write(&file_path, "v2-external").unwrap();
        let err = fs_svc.write_atomic(&scope, &file_path, b"v3").unwrap_err();
        assert!(matches!(err, FileSystemError::StaleFile(_)));

        // Re-read then atomic write succeeds
        let snap2 = fs_svc.snapshot(&scope, &file_path).unwrap();
        assert_eq!(snap2.text().unwrap(), "v2-external");
        let updated = fs_svc.write_atomic(&scope, &file_path, b"v3").unwrap();
        assert_eq!(updated.text().unwrap(), "v3");

        // Reserved execution journal path cannot be mutated
        let forbidden = paths.executions_dir().join("tamper.jsonl");
        let err = fs_svc.write_atomic(&scope, &forbidden, b"{}").unwrap_err();
        assert!(matches!(err, FileSystemError::ReservedJournalPath));
    }

    #[test]
    fn generates_unified_diff() {
        let diff = build_unified_diff("demo.rs", "fn a() {}\n", "fn b() {}\n");
        assert!(diff.contains("--- a/demo.rs"));
        assert!(diff.contains("+++ b/demo.rs"));
        assert!(diff.contains("-fn a() {}"));
        assert!(diff.contains("+fn b() {}"));
    }
}
