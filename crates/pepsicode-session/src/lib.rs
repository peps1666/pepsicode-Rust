//! Session persistence and resume compatible with Python PepsiCode's
//! `~/.pepsi-code/sessions/<id>.json` and `~/.pepsi-code/sessions_index.json`.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use pepsicode_config::{ConfigPaths, atomic_write_bytes};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum SessionError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Session not found: {0}")]
    NotFound(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionMetadata {
    pub session_id: String,
    pub created_at: f64,
    pub updated_at: f64,
    #[serde(default)]
    pub first_message: String,
    #[serde(default)]
    pub last_message: String,
    #[serde(default)]
    pub message_count: usize,
    #[serde(default)]
    pub workspace: String,
    #[serde(default)]
    pub has_visible_content: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionData {
    pub session_id: String,
    pub created_at: f64,
    pub updated_at: f64,
    pub workspace: String,
    #[serde(default)]
    pub messages: Vec<Value>,
    #[serde(default)]
    pub transcript_entries: Vec<Value>,
    #[serde(default)]
    pub history: Vec<String>,
    #[serde(default = "default_empty_obj")]
    pub permissions_summary: Value,
    #[serde(default)]
    pub skills: Vec<Value>,
    #[serde(default)]
    pub mcp_servers: Vec<Value>,
    #[serde(default = "default_permission_mode")]
    pub permission_mode: String,
    #[serde(default = "default_access_mode")]
    pub access_mode: String,
    #[serde(default = "default_profile")]
    pub profile: String,
    #[serde(default)]
    pub plan_file_path: Option<String>,
    #[serde(default)]
    pub model_settings: BTreeMap<String, String>,
    #[serde(default)]
    pub verification_state: Option<Value>,
    #[serde(default)]
    pub execution_state: Option<Map<String, Value>>,
    #[serde(default)]
    pub task_control: Map<String, Value>,
    #[serde(default = "default_agent_traces")]
    pub agent_traces: Value,
    #[serde(default)]
    pub loaded_tools: Option<Vec<String>>,
    #[serde(default)]
    pub tree: Map<String, Value>,
    #[serde(default)]
    pub parent_session_id: Option<String>,
    #[serde(default)]
    pub parent_entry_id: Option<String>,
    pub metadata: SessionMetadata,
}

fn default_empty_obj() -> Value {
    Value::Object(Map::new())
}
fn default_permission_mode() -> String {
    "default".into()
}
fn default_access_mode() -> String {
    "auto".into()
}
fn default_profile() -> String {
    "default".into()
}
fn default_agent_traces() -> Value {
    json!({"records": []})
}

fn now_unix_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

impl SessionData {
    pub fn new(workspace: impl Into<String>) -> Self {
        let now = now_unix_secs();
        let session_id = Uuid::new_v4().to_string();
        let workspace = workspace.into();
        let metadata = SessionMetadata {
            session_id: session_id.clone(),
            created_at: now,
            updated_at: now,
            first_message: String::new(),
            last_message: String::new(),
            message_count: 0,
            workspace: workspace.clone(),
            has_visible_content: Some(false),
        };
        Self {
            session_id,
            created_at: now,
            updated_at: now,
            workspace,
            messages: Vec::new(),
            transcript_entries: Vec::new(),
            history: Vec::new(),
            permissions_summary: default_empty_obj(),
            skills: Vec::new(),
            mcp_servers: Vec::new(),
            permission_mode: default_permission_mode(),
            access_mode: default_access_mode(),
            profile: default_profile(),
            plan_file_path: None,
            model_settings: BTreeMap::new(),
            verification_state: None,
            execution_state: None,
            task_control: Map::new(),
            agent_traces: default_agent_traces(),
            loaded_tools: None,
            tree: Map::new(),
            parent_session_id: None,
            parent_entry_id: None,
            metadata,
        }
    }

    /// Normalize legacy access_mode values identically to `recover_session`.
    pub fn normalize_legacy_fields(&mut self) {
        self.access_mode = match self.access_mode.as_str() {
            "trust_commands" => "auto".into(),
            "default" => "ask".into(),
            other => other.to_string(),
        };
    }

    pub fn has_recoverable_content(&self, include_service: bool) -> bool {
        fn is_visible_msg(msg: &Value) -> bool {
            let Some(obj) = msg.as_object() else {
                return false;
            };
            if obj
                .get("internal")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                return false;
            }
            if !matches!(
                obj.get("role").and_then(Value::as_str),
                Some("user") | Some("assistant")
            ) {
                return false;
            }
            let content = obj.get("displayContent").or_else(|| obj.get("content"));
            match content {
                Some(Value::String(s)) => !s.trim().is_empty(),
                Some(Value::Null) | None => false,
                Some(_) => true,
            }
        }

        if self.messages.iter().any(is_visible_msg) {
            return true;
        }
        if let Some(nodes) = self.tree.get("nodes").and_then(Value::as_array)
            && nodes
                .iter()
                .filter_map(|n| n.get("message"))
                .any(is_visible_msg)
        {
            return true;
        }
        if self.transcript_entries.iter().any(|entry| {
            entry.get("kind").and_then(Value::as_str) == Some("user")
                && entry
                    .get("body")
                    .and_then(Value::as_str)
                    .is_some_and(|b| !b.trim().is_empty())
        }) {
            return true;
        }
        if self.execution_state.is_some()
            || (include_service && self.profile != "default")
            || self
                .plan_file_path
                .as_ref()
                .is_some_and(|p| Path::new(p).is_file())
        {
            return true;
        }
        if let Some(vs) = &self.verification_state
            && (vs.get("pending").and_then(Value::as_bool).unwrap_or(false)
                || vs.get("last_report").is_some_and(|v| !v.is_null()))
        {
            return true;
        }
        self.task_control
            .iter()
            .any(|(k, v)| k != "version" && !v.is_null() && v != &json!({}) && v != &json!([]))
    }

    pub fn update_metadata(&mut self) {
        self.updated_at = now_unix_secs();
        self.metadata.updated_at = self.updated_at;
        self.metadata.message_count = self.messages.len();
        self.metadata.has_visible_content = Some(self.has_recoverable_content(false));

        self.metadata.first_message.clear();
        for msg in &self.messages {
            let Some(obj) = msg.as_object() else {
                continue;
            };
            if obj.get("role").and_then(Value::as_str) == Some("user")
                && !obj
                    .get("internal")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            {
                let content = obj
                    .get("displayContent")
                    .or_else(|| obj.get("content"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                self.metadata.first_message = truncate_chars(content, 100);
                break;
            }
        }

        self.metadata.last_message.clear();
        for msg in self.messages.iter().rev() {
            let Some(obj) = msg.as_object() else {
                continue;
            };
            if matches!(
                obj.get("role").and_then(Value::as_str),
                Some("user") | Some("assistant")
            ) && !obj
                .get("internal")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                let content = obj.get("content").and_then(Value::as_str).unwrap_or("");
                self.metadata.last_message = truncate_chars(content, 100);
                break;
            }
        }
    }
}

pub struct SessionStore {
    paths: ConfigPaths,
}

impl SessionStore {
    pub fn new(paths: ConfigPaths) -> Self {
        Self { paths }
    }

    pub fn session_file(&self, session_id: &str) -> PathBuf {
        self.paths.sessions_dir().join(format!("{session_id}.json"))
    }

    pub fn load_index(&self) -> BTreeMap<String, SessionMetadata> {
        let index_path = self.paths.sessions_index_path();
        let Ok(raw) = fs::read_to_string(index_path) else {
            return BTreeMap::new();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    /// Resolve a full session id from an exact id or a unique prefix.
    pub fn resolve_session_id(&self, query: &str) -> Option<String> {
        let candidate = query.trim();
        if candidate.is_empty() {
            return None;
        }
        if self.session_file(candidate).is_file() {
            return Some(candidate.to_string());
        }
        let mut matches: Vec<String> = self
            .load_index()
            .keys()
            .filter(|sid| sid.starts_with(candidate))
            .cloned()
            .collect();
        if matches.is_empty()
            && let Ok(entries) = fs::read_dir(self.paths.sessions_dir())
        {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file()
                    && path.extension().and_then(|e| e.to_str()) == Some("json")
                    && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                    && stem.starts_with(candidate)
                {
                    matches.push(stem.to_string());
                }
            }
        }
        if matches.len() == 1 {
            matches.pop()
        } else {
            None
        }
    }

    pub fn list_sessions(&self) -> Vec<SessionMetadata> {
        let mut items: Vec<SessionMetadata> = self.load_index().into_values().collect();
        items.sort_by(|a, b| {
            b.updated_at
                .partial_cmp(&a.updated_at)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        items
    }

    pub fn load_session(&self, session_id: &str) -> Result<SessionData, SessionError> {
        let resolved = self
            .resolve_session_id(session_id)
            .ok_or_else(|| SessionError::NotFound(session_id.to_string()))?;
        let raw = fs::read_to_string(self.session_file(&resolved))?;
        let mut session: SessionData = serde_json::from_str(&raw)?;
        session.normalize_legacy_fields();
        Ok(session)
    }

    pub fn save_session(&self, session: &mut SessionData) -> Result<bool, SessionError> {
        let session_path = self.session_file(&session.session_id);
        if !session_path.exists() && !session.has_recoverable_content(true) {
            return Ok(false);
        }
        session.update_metadata();
        fs::create_dir_all(self.paths.sessions_dir())?;

        let mut payload = serde_json::to_vec(session)?;
        payload.push(b'\n');
        atomic_write_bytes(&session_path, &payload, true)?;

        // Update auxiliary index under cross-process OS lock (`sessions_index.lock`).
        let index_path = self.paths.sessions_index_path();
        if let Some(parent) = index_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(index_path.with_extension("lock"))?;
        lock_file.lock()?;
        let mut index = self.load_index();
        index.insert(session.session_id.clone(), session.metadata.clone());
        let mut index_bytes = serde_json::to_vec(&index)?;
        index_bytes.push(b'\n');
        let res = atomic_write_bytes(&index_path, &index_bytes, true);
        let _ = lock_file.unlock();
        res?;
        Ok(true)
    }

    pub fn delete_session(&self, session_id: &str) -> Result<bool, SessionError> {
        let Some(resolved) = self.resolve_session_id(session_id) else {
            return Ok(false);
        };
        let path = self.session_file(&resolved);
        if path.exists() {
            fs::remove_file(&path)?;
        }
        let index_path = self.paths.sessions_index_path();
        if let Some(parent) = index_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(index_path.with_extension("lock"))?;
        lock_file.lock()?;
        let mut index = self.load_index();
        index.remove(&resolved);
        let mut index_bytes = serde_json::to_vec(&index)?;
        index_bytes.push(b'\n');
        let res = atomic_write_bytes(&index_path, &index_bytes, true);
        let _ = lock_file.unlock();
        res?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn saves_loads_resolves_prefix_and_migrates_legacy_python_session() {
        let tmp = TempDir::new().unwrap();
        let paths = ConfigPaths::from_home(tmp.path());
        let store = SessionStore::new(paths.clone());

        // Blank session is not persisted
        let mut blank = SessionData::new("/tmp/ws");
        assert!(!store.save_session(&mut blank).unwrap());

        // Session with user message persists and updates index
        let mut s = SessionData::new("/tmp/ws");
        s.messages
            .push(json!({"role": "user", "content": "Rewrite core in Rust"}));
        assert!(store.save_session(&mut s).unwrap());

        let prefix = &s.session_id[..8];
        let loaded = store.load_session(prefix).unwrap();
        assert_eq!(loaded.session_id, s.session_id);
        assert_eq!(loaded.metadata.first_message, "Rewrite core in Rust");
        assert_eq!(store.list_sessions().len(), 1);

        // Legacy Python session fixture with `trust_commands`
        let legacy_path = paths.sessions_dir().join("legacy-001.json");
        fs::write(
            &legacy_path,
            serde_json::to_string(&json!({
                "session_id": "legacy-001",
                "created_at": 100.0,
                "updated_at": 200.0,
                "workspace": "/old/ws",
                "access_mode": "trust_commands",
                "messages": [{"role": "user", "content": "hi"}],
                "metadata": {
                    "session_id": "legacy-001",
                    "created_at": 100.0,
                    "updated_at": 200.0,
                    "first_message": "hi",
                    "last_message": "hi",
                    "message_count": 1,
                    "workspace": "/old/ws"
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let migrated = store.load_session("legacy-001").unwrap();
        assert_eq!(migrated.access_mode, "auto");
    }
}
