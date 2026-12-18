//! Durable execution records and recovery of interrupted calls.
//!
//! 1:1 compatible with `pepsicode/execution/journal.py`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use pepsicode_config::ConfigPaths;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum JournalError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Execution journal contains a corrupt committed record")]
    CorruptCommittedRecord,
    #[error("Recovery journal must belong to this workspace's execution directory")]
    OutsideExecutionDirectory,
}

/// Append-before-dispatch JSONL execution journal.
pub struct ExecutionJournal {
    path: PathBuf,
    lock: Mutex<bool>,
}

impl ExecutionJournal {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Mutex::new(false),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn requires_fsync(event: &str, data: &Map<String, Value>) -> bool {
        if event == "tool/started" {
            return data
                .get("mutating")
                .and_then(Value::as_bool)
                .unwrap_or(true);
        }
        if matches!(event, "recovery/pending" | "tool/reconciled")
            || event.ends_with("/prepared")
            || event.ends_with("/committed")
        {
            return true;
        }
        if event == "tool/settled" {
            return data.get("state").and_then(Value::as_str) == Some("unknown")
                || data.get("effect_state").and_then(Value::as_str) == Some("unknown");
        }
        false
    }

    pub fn append(&self, event: &str, mut data: Map<String, Value>) -> Result<(), JournalError> {
        let sync = Self::requires_fsync(event, &data);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);

        let mut record = Map::new();
        record.insert("event".into(), json!(event));
        record.insert("time".into(), json!(now));
        record.append(&mut data);

        let mut payload = serde_json::to_string(&Value::Object(record))?;
        payload.push('\n');

        let mut dir_ready = self.lock.lock().expect("journal mutex poisoned");
        if !*dir_ready {
            if let Some(parent) = self.path.parent() {
                fs::create_dir_all(parent)?;
            }
            *dir_ready = true;
        }

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(payload.as_bytes())?;
        file.flush()?;
        if sync {
            file.sync_all()?;
        }
        Ok(())
    }

    /// Read all committed JSONL records.
    ///
    /// An unterminated final line (crash mid-write) is ignored; any corrupt
    /// newline-terminated or non-final record returns `CorruptCommittedRecord`.
    pub fn read(path: &Path) -> Result<Vec<Map<String, Value>>, JournalError> {
        let file = fs::File::open(path)?;
        let mut reader = BufReader::new(file);
        let mut records = Vec::new();
        let mut line = String::new();

        loop {
            line.clear();
            let n = reader.read_line(&mut line)?;
            if n == 0 {
                break;
            }
            match serde_json::from_str::<Value>(&line) {
                Ok(Value::Object(map)) => records.push(map),
                Ok(_) | Err(_) => {
                    let has_newline = line.ends_with('\n');
                    let mut trailing = String::new();
                    let has_more = reader.read_line(&mut trailing)? > 0;
                    if has_newline || has_more {
                        return Err(JournalError::CorruptCommittedRecord);
                    }
                    break;
                }
            }
        }
        Ok(records)
    }

    /// Compute unresolved/unknown tool calls from a persisted journal.
    pub fn interrupted_calls(path: &Path) -> Result<Vec<Map<String, Value>>, JournalError> {
        let mut pending: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
        let mut finished_background: BTreeSet<String> = BTreeSet::new();

        for record in Self::read(path)? {
            let Some(event) = record.get("event").and_then(Value::as_str) else {
                return Err(JournalError::CorruptCommittedRecord);
            };
            match event {
                "recovery/pending" => {
                    let calls = record
                        .get("calls")
                        .and_then(Value::as_array)
                        .ok_or(JournalError::CorruptCommittedRecord)?;
                    for call in calls {
                        let obj = call
                            .as_object()
                            .ok_or(JournalError::CorruptCommittedRecord)?;
                        let call_id = obj
                            .get("call_id")
                            .and_then(Value::as_str)
                            .ok_or(JournalError::CorruptCommittedRecord)?;
                        pending.insert(call_id.to_string(), obj.clone());
                    }
                }
                "tool/started" => {
                    let call_id = record
                        .get("call_id")
                        .and_then(Value::as_str)
                        .ok_or(JournalError::CorruptCommittedRecord)?;
                    pending.insert(call_id.to_string(), record);
                }
                "tool/reconciled" => {
                    if let Some(call_id) = record.get("call_id").and_then(Value::as_str) {
                        pending.remove(call_id);
                    }
                }
                "background/settled" => {
                    if record.get("state").and_then(Value::as_str) == Some("completed")
                        && let Some(call_id) = record.get("call_id").and_then(Value::as_str)
                    {
                        finished_background.insert(call_id.to_string());
                        pending.remove(call_id);
                    }
                }
                "tool/settled" => {
                    let Some(call_id) = record.get("call_id").and_then(Value::as_str) else {
                        return Err(JournalError::CorruptCommittedRecord);
                    };
                    let state = record.get("state").and_then(Value::as_str);
                    let effect_state = record.get("effect_state").and_then(Value::as_str);
                    if state == Some("running") && finished_background.contains(call_id) {
                        pending.remove(call_id);
                    }
                    if !matches!(state, Some("unknown") | Some("running"))
                        && effect_state != Some("unknown")
                    {
                        pending.remove(call_id);
                    }
                }
                _ => {}
            }
        }

        Ok(pending
            .into_values()
            .map(|mut rec| {
                rec.insert("state".into(), json!("unknown"));
                rec.insert(
                    "retry".into(),
                    json!("inspect external state before retrying mutations"),
                );
                rec
            })
            .collect())
    }
}

/// Normalize path case matching Python's `os.path.normcase` for workspace digest compatibility.
pub fn normcase_path_string(path: &Path) -> String {
    let resolved = canonicalize_best_effort(path);
    let raw = strip_windows_verbatim_prefix(&resolved.to_string_lossy());
    #[cfg(windows)]
    {
        raw.replace('/', "\\").to_lowercase()
    }
    #[cfg(not(windows))]
    {
        raw
    }
}

pub(crate) fn canonicalize_best_effort(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub(crate) fn strip_windows_verbatim_prefix(raw: &str) -> String {
    #[cfg(windows)]
    {
        if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
            return format!(r"\\{rest}");
        }
        if let Some(rest) = raw.strip_prefix(r"\\?\") {
            return rest.to_string();
        }
        raw.to_string()
    }
    #[cfg(not(windows))]
    {
        raw.to_string()
    }
}

/// Compute `~/.pepsi-code/executions/<sha256(normcase(resolved_cwd))>`.
pub fn execution_journal_dir(paths: &ConfigPaths, cwd: &Path) -> PathBuf {
    let normalized = normcase_path_string(cwd);
    let mut hasher = Sha256::new();
    hasher.update(normalized.as_bytes());
    let digest = format!("{:x}", hasher.finalize());
    canonicalize_best_effort(&paths.executions_dir().join(digest))
}

/// Recover interrupted tool calls from a previously persisted `execution_state` object.
pub fn recover_execution_calls(
    paths: &ConfigPaths,
    cwd: &Path,
    previous: Option<&Map<String, Value>>,
) -> Result<Vec<Map<String, Value>>, JournalError> {
    let Some(prev) = previous else {
        return Ok(Vec::new());
    };
    let Some(journal_str) = prev.get("journal").and_then(Value::as_str) else {
        return Ok(Vec::new());
    };
    if journal_str.is_empty() {
        return Ok(Vec::new());
    }

    let path = canonicalize_best_effort(Path::new(journal_str));
    let reserved = canonicalize_best_effort(&cwd.join(".pepsi-code").join("executions"));
    let global_dir = execution_journal_dir(paths, cwd);
    let parent = path.parent().map(canonicalize_best_effort);
    let ext_ok = path.extension().and_then(|e| e.to_str()) == Some("jsonl");

    let parent_allowed = parent.as_ref().is_some_and(|p| {
        normcase_path_string(p) == normcase_path_string(&reserved)
            || normcase_path_string(p) == normcase_path_string(&global_dir)
    });

    if !parent_allowed || !ext_ok {
        return Err(JournalError::OutsideExecutionDirectory);
    }

    match ExecutionJournal::interrupted_calls(&path) {
        Ok(calls) => Ok(calls),
        Err(err) => {
            let mut fallback = Map::new();
            let task_id = prev
                .get("task_id")
                .and_then(Value::as_str)
                .unwrap_or("unreadable-journal");
            fallback.insert("call_id".into(), json!(task_id));
            fallback.insert("tool".into(), json!("unreadable journal"));
            fallback.insert("error".into(), json!(err.to_string()));
            Ok(vec![fallback])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn tracks_interrupted_and_reconciled_calls() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("task-1.jsonl");
        let journal = ExecutionJournal::new(&path);

        let mut started1 = Map::new();
        started1.insert("call_id".into(), json!("c1"));
        started1.insert("tool".into(), json!("edit_file"));
        started1.insert("mutating".into(), json!(true));
        journal.append("tool/started", started1).unwrap();

        let mut started2 = Map::new();
        started2.insert("call_id".into(), json!("c2"));
        started2.insert("tool".into(), json!("run_command"));
        journal.append("tool/started", started2).unwrap();

        let mut settled1 = Map::new();
        settled1.insert("call_id".into(), json!("c1"));
        settled1.insert("state".into(), json!("completed"));
        settled1.insert("effect_state".into(), json!("committed"));
        journal.append("tool/settled", settled1).unwrap();

        let pending = ExecutionJournal::interrupted_calls(&path).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["call_id"], "c2");
        assert_eq!(pending[0]["state"], "unknown");
    }

    #[test]
    fn ignores_torn_tail_but_rejects_corrupt_committed_line() {
        let tmp = TempDir::new().unwrap();
        let torn = tmp.path().join("torn.jsonl");
        fs::write(
            &torn,
            "{\"event\":\"tool/started\",\"call_id\":\"c1\"}\n{\"event\":\"trun",
        )
        .unwrap();
        let records = ExecutionJournal::read(&torn).unwrap();
        assert_eq!(records.len(), 1);

        let corrupt = tmp.path().join("corrupt.jsonl");
        fs::write(
            &corrupt,
            "{\"event\":\"tool/started\",\"call_id\":\"c1\"}\nnot-json\n",
        )
        .unwrap();
        let err = ExecutionJournal::read(&corrupt).unwrap_err();
        assert!(matches!(err, JournalError::CorruptCommittedRecord));
    }

    #[test]
    fn rejects_recovery_journal_outside_workspace_execution_dir() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_home(tmp.path().join("home"));
        let cwd = tmp.path().join("workspace");
        fs::create_dir_all(&cwd).unwrap();
        let foreign = tmp.path().join("evil.jsonl");
        fs::write(&foreign, "").unwrap();

        let mut prev = Map::new();
        prev.insert("journal".into(), json!(foreign.display().to_string()));
        let err = recover_execution_calls(&paths, &cwd, Some(&prev)).unwrap_err();
        assert!(matches!(err, JournalError::OutsideExecutionDirectory));
    }
}
