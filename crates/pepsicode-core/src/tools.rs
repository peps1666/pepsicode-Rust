//! Builtin tool registry and core tools routed strictly through `pepsicode-execution`
//! and `PermissionManager`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use pepsicode_execution::{
    ExecutionScope, FileSystemService, ReconcileOutcome, build_unified_diff, run_managed_process,
};
use pepsicode_llm::ToolSchema;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use walkdir::WalkDir;

use crate::permissions::PermissionManager;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCapability {
    ReadOnly,
    Mutating,
    Process,
    External,
}

#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
    pub status: String,
    pub exit_code: Option<i32>,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            status: "completed".into(),
            exit_code: None,
        }
    }

    pub fn err(status: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            status: status.into(),
            exit_code: None,
        }
    }
}

pub struct ToolContext<'a> {
    pub cwd: &'a Path,
    pub scope: &'a ExecutionScope,
    pub fs: &'a FileSystemService,
    pub permissions: &'a PermissionManager,
    pub todos: &'a Mutex<Vec<Value>>,
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn capability(&self) -> ToolCapability;
    fn input_schema(&self) -> Value;
    async fn execute(&self, ctx: &ToolContext<'_>, input: Value) -> ToolOutput;
}

pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self {
            tools: BTreeMap::new(),
        }
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.name().to_string(), tool);
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    pub fn list_names(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    pub fn schemas(&self) -> Vec<ToolSchema> {
        self.tools
            .values()
            .map(|t| ToolSchema {
                name: t.name().to_string(),
                description: t.description().to_string(),
                input_schema: t.input_schema(),
            })
            .collect()
    }
}

impl Default for ToolRegistry {
    fn default() -> Self {
        default_tool_registry()
    }
}

pub fn default_tool_registry() -> ToolRegistry {
    let mut reg = ToolRegistry::new();
    reg.register(Arc::new(ReadFileTool));
    reg.register(Arc::new(WriteFileTool));
    reg.register(Arc::new(EditFileTool));
    reg.register(Arc::new(DeleteFileTool));
    reg.register(Arc::new(ListFilesTool));
    reg.register(Arc::new(GrepFilesTool));
    reg.register(Arc::new(RunCommandTool));
    reg.register(Arc::new(TodoWriteTool));
    reg.register(Arc::new(ExecutionStatusTool));
    reg.register(Arc::new(ExitPlanModeTool));
    crate::tools_extra::register_extended_tools(&mut reg);
    reg
}

fn resolve_input_path(cwd: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

struct ReadFileTool;

#[async_trait]
impl Tool for ReadFileTool {
    fn name(&self) -> &'static str {
        "read_file"
    }
    fn description(&self) -> &'static str {
        "Read a text file with optional 1-based line range and record its SHA-256 read version."
    }
    fn capability(&self) -> ToolCapability {
        ToolCapability::ReadOnly
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File path relative to workspace or absolute"},
                "start_line": {"type": "integer", "minimum": 1},
                "end_line": {"type": "integer", "minimum": 1}
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, ctx: &ToolContext<'_>, input: Value) -> ToolOutput {
        let Some(path_str) = input.get("path").and_then(Value::as_str) else {
            return ToolOutput::err("invalid_input", "Missing required parameter: path");
        };
        let path = resolve_input_path(ctx.cwd, path_str);
        match ctx.fs.snapshot(ctx.scope, &path) {
            Ok(snap) => {
                if snap.content.is_none() {
                    return ToolOutput::err("error", format!("File not found: {}", path.display()));
                }
                let text = match snap.text() {
                    Ok(t) => t,
                    Err(e) => return ToolOutput::err("error", format!("Invalid UTF-8 file: {e}")),
                };
                let lines: Vec<&str> = text.lines().collect();
                let start = input
                    .get("start_line")
                    .and_then(Value::as_u64)
                    .map(|v| v.max(1) as usize)
                    .unwrap_or(1);
                let end = input
                    .get("end_line")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize)
                    .unwrap_or(lines.len().max(1));

                let mut rendered = String::new();
                for (idx, line) in lines.iter().enumerate() {
                    let lineno = idx + 1;
                    if lineno >= start && lineno <= end {
                        rendered.push_str(&format!("{lineno}: {line}\n"));
                    }
                }
                ToolOutput::ok(rendered)
            }
            Err(e) => ToolOutput::err("error", e.to_string()),
        }
    }
}

struct WriteFileTool;

#[async_trait]
impl Tool for WriteFileTool {
    fn name(&self) -> &'static str {
        "write_file"
    }
    fn description(&self) -> &'static str {
        "Create or overwrite a file atomically with permission check and unified diff preview."
    }
    fn capability(&self) -> ToolCapability {
        ToolCapability::Mutating
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "content": {"type": "string"}
            },
            "required": ["path", "content"]
        })
    }

    async fn execute(&self, ctx: &ToolContext<'_>, input: Value) -> ToolOutput {
        let (Some(path_str), Some(content)) = (
            input.get("path").and_then(Value::as_str),
            input.get("content").and_then(Value::as_str),
        ) else {
            return ToolOutput::err(
                "invalid_input",
                "Missing required parameters: path, content",
            );
        };
        let path = resolve_input_path(ctx.cwd, path_str);
        let before = std::fs::read_to_string(&path).unwrap_or_default();
        let diff = build_unified_diff(path_str, &before, content);
        let outcome = ctx
            .permissions
            .check_edit(
                self.name(),
                &path,
                &format!("Write file {path_str}"),
                Some(diff),
                &ctx.scope.task_id,
            )
            .await;
        if !outcome.allowed {
            return ToolOutput::err(
                "blocked",
                outcome.reason.unwrap_or_else(|| "Permission denied".into()),
            );
        }
        match ctx.fs.write_atomic(ctx.scope, &path, content.as_bytes()) {
            Ok(snap) => ToolOutput::ok(format!(
                "Wrote {} ({} bytes, sha256={})",
                snap.path.display(),
                content.len(),
                &snap.version[..snap.version.len().min(12)]
            )),
            Err(e) => ToolOutput::err("error", e.to_string()),
        }
    }
}

struct EditFileTool;

#[async_trait]
impl Tool for EditFileTool {
    fn name(&self) -> &'static str {
        "edit_file"
    }
    fn description(&self) -> &'static str {
        "Replace an exact string in an existing file using CAS read-version checks and atomic publication."
    }
    fn capability(&self) -> ToolCapability {
        ToolCapability::Mutating
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "old_text": {"type": "string"},
                "new_text": {"type": "string"}
            },
            "required": ["path", "old_text", "new_text"]
        })
    }

    async fn execute(&self, ctx: &ToolContext<'_>, input: Value) -> ToolOutput {
        let (Some(path_str), Some(old_text), Some(new_text)) = (
            input.get("path").and_then(Value::as_str),
            input.get("old_text").and_then(Value::as_str),
            input.get("new_text").and_then(Value::as_str),
        ) else {
            return ToolOutput::err(
                "invalid_input",
                "Missing required parameters: path, old_text, new_text",
            );
        };
        let path = resolve_input_path(ctx.cwd, path_str);
        let snap = match ctx.fs.snapshot(ctx.scope, &path) {
            Ok(s) => s,
            Err(e) => return ToolOutput::err("error", e.to_string()),
        };
        if snap.content.is_none() {
            return ToolOutput::err("error", format!("File not found: {}", path.display()));
        }
        let before = match snap.text() {
            Ok(t) => t,
            Err(e) => return ToolOutput::err("error", format!("Invalid UTF-8: {e}")),
        };
        if !before.contains(old_text) {
            return ToolOutput::err("error", "old_text was not found in target file");
        }
        let after = before.replacen(old_text, new_text, 1);
        let diff = build_unified_diff(path_str, &before, &after);
        let outcome = ctx
            .permissions
            .check_edit(
                self.name(),
                &path,
                &format!("Edit file {path_str}"),
                Some(diff.clone()),
                &ctx.scope.task_id,
            )
            .await;
        if !outcome.allowed {
            return ToolOutput::err(
                "blocked",
                outcome.reason.unwrap_or_else(|| "Permission denied".into()),
            );
        }
        match ctx.fs.write_atomic(ctx.scope, &path, after.as_bytes()) {
            Ok(_) => ToolOutput::ok(diff),
            Err(e) => ToolOutput::err("error", e.to_string()),
        }
    }
}

struct DeleteFileTool;

#[async_trait]
impl Tool for DeleteFileTool {
    fn name(&self) -> &'static str {
        "delete_file"
    }
    fn description(&self) -> &'static str {
        "Delete a single file after checking permissions and journaling."
    }
    fn capability(&self) -> ToolCapability {
        ToolCapability::Mutating
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"}
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, ctx: &ToolContext<'_>, input: Value) -> ToolOutput {
        let Some(path_str) = input.get("path").and_then(Value::as_str) else {
            return ToolOutput::err("invalid_input", "Missing required parameter: path");
        };
        let path = resolve_input_path(ctx.cwd, path_str);
        if ctx.scope.has_unknown() {
            return ToolOutput::err(
                "blocked",
                "Reconcile unknown operations before further writes",
            );
        }
        let outcome = ctx
            .permissions
            .check_edit(
                self.name(),
                &path,
                &format!("Delete file {path_str}"),
                None,
                &ctx.scope.task_id,
            )
            .await;
        if !outcome.allowed {
            return ToolOutput::err(
                "blocked",
                outcome.reason.unwrap_or_else(|| "Permission denied".into()),
            );
        }
        match std::fs::remove_file(&path) {
            Ok(()) => ToolOutput::ok(format!("Deleted {}", path.display())),
            Err(e) => ToolOutput::err("error", e.to_string()),
        }
    }
}

struct ListFilesTool;

#[async_trait]
impl Tool for ListFilesTool {
    fn name(&self) -> &'static str {
        "list_files"
    }
    fn description(&self) -> &'static str {
        "List workspace files with optional relative root and max depth."
    }
    fn capability(&self) -> ToolCapability {
        ToolCapability::ReadOnly
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "max_depth": {"type": "integer", "minimum": 1, "maximum": 10},
                "limit": {"type": "integer", "minimum": 1, "maximum": 500}
            }
        })
    }

    async fn execute(&self, ctx: &ToolContext<'_>, input: Value) -> ToolOutput {
        let base = input
            .get("path")
            .and_then(Value::as_str)
            .map(|p| resolve_input_path(ctx.cwd, p))
            .unwrap_or_else(|| ctx.cwd.to_path_buf());
        let max_depth = input.get("max_depth").and_then(Value::as_u64).unwrap_or(4) as usize;
        let limit = input.get("limit").and_then(Value::as_u64).unwrap_or(200) as usize;

        let mut results = Vec::new();
        for entry in WalkDir::new(&base)
            .max_depth(max_depth)
            .into_iter()
            .filter_entry(|e| {
                let name = e.file_name().to_string_lossy();
                !matches!(
                    name.as_ref(),
                    ".git" | "node_modules" | "target" | "__pycache__" | ".venv"
                )
            })
            .flatten()
        {
            if entry.path() == base {
                continue;
            }
            let rel = entry
                .path()
                .strip_prefix(&base)
                .unwrap_or_else(|_| entry.path());
            let suffix = if entry.file_type().is_dir() { "/" } else { "" };
            results.push(format!("{}{}", rel.display(), suffix));
            if results.len() >= limit {
                results.push(format!("... (truncated at {limit} entries)"));
                break;
            }
        }
        ToolOutput::ok(results.join("\n"))
    }
}

struct GrepFilesTool;

#[async_trait]
impl Tool for GrepFilesTool {
    fn name(&self) -> &'static str {
        "grep_files"
    }
    fn description(&self) -> &'static str {
        "Search text files in the workspace using a regular expression."
    }
    fn capability(&self) -> ToolCapability {
        ToolCapability::ReadOnly
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string"},
                "path": {"type": "string"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 200}
            },
            "required": ["pattern"]
        })
    }

    async fn execute(&self, ctx: &ToolContext<'_>, input: Value) -> ToolOutput {
        let Some(pattern) = input.get("pattern").and_then(Value::as_str) else {
            return ToolOutput::err("invalid_input", "Missing required parameter: pattern");
        };
        let re = match Regex::new(pattern) {
            Ok(r) => r,
            Err(e) => return ToolOutput::err("invalid_input", format!("Invalid regex: {e}")),
        };
        let base = input
            .get("path")
            .and_then(Value::as_str)
            .map(|p| resolve_input_path(ctx.cwd, p))
            .unwrap_or_else(|| ctx.cwd.to_path_buf());
        let limit = input.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize;

        let mut matches = Vec::new();
        for entry in WalkDir::new(&base)
            .into_iter()
            .filter_entry(|e| {
                let name = e.file_name().to_string_lossy();
                !matches!(
                    name.as_ref(),
                    ".git" | "node_modules" | "target" | "__pycache__" | ".venv"
                )
            })
            .flatten()
        {
            if !entry.file_type().is_file() {
                continue;
            }
            if entry.metadata().map(|m| m.len()).unwrap_or(u64::MAX) > 1_048_576 {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            let rel = entry
                .path()
                .strip_prefix(ctx.cwd)
                .unwrap_or_else(|_| entry.path());
            for (idx, line) in text.lines().enumerate() {
                if re.is_match(line) {
                    matches.push(format!("{}:{}: {}", rel.display(), idx + 1, line.trim()));
                    if matches.len() >= limit {
                        return ToolOutput::ok(matches.join("\n"));
                    }
                }
            }
        }
        if matches.is_empty() {
            ToolOutput::ok("(no matches)")
        } else {
            ToolOutput::ok(matches.join("\n"))
        }
    }
}

struct RunCommandTool;

#[async_trait]
impl Tool for RunCommandTool {
    fn name(&self) -> &'static str {
        "run_command"
    }
    fn description(&self) -> &'static str {
        "Run a local command through the execution boundary with approval, timeout, and process-tree termination."
    }
    fn capability(&self) -> ToolCapability {
        ToolCapability::Process
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "Shell command string"},
                "argv": {"type": "array", "items": {"type": "string"}, "description": "Explicit argv"},
                "cwd": {"type": "string"},
                "timeout_seconds": {"type": "integer", "minimum": 1, "maximum": 600}
            }
        })
    }

    async fn execute(&self, ctx: &ToolContext<'_>, input: Value) -> ToolOutput {
        let argv: Vec<String> = if let Some(arr) = input.get("argv").and_then(Value::as_array) {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        } else if let Some(cmd) = input.get("command").and_then(Value::as_str) {
            #[cfg(windows)]
            {
                vec!["cmd.exe".into(), "/d".into(), "/c".into(), cmd.to_string()]
            }
            #[cfg(not(windows))]
            {
                vec!["sh".into(), "-c".into(), cmd.to_string()]
            }
        } else {
            return ToolOutput::err("invalid_input", "Provide either `argv` or `command`");
        };

        let cwd = input
            .get("cwd")
            .and_then(Value::as_str)
            .map(|p| resolve_input_path(ctx.cwd, p))
            .unwrap_or_else(|| ctx.cwd.to_path_buf());
        let timeout = Duration::from_secs(
            input
                .get("timeout_seconds")
                .and_then(Value::as_u64)
                .unwrap_or(60),
        );

        let outcome = ctx
            .permissions
            .check_command(&argv, &cwd, &ctx.scope.task_id)
            .await;
        if !outcome.allowed {
            return ToolOutput::err(
                "blocked",
                outcome.reason.unwrap_or_else(|| "Permission denied".into()),
            );
        }

        match run_managed_process(ctx.scope, &argv, &cwd, None, Some(timeout)) {
            Ok(res) => {
                let mut text = String::new();
                if !res.stdout.is_empty() {
                    text.push_str(&res.stdout);
                }
                if !res.stderr.is_empty() {
                    if !text.is_empty() && !text.ends_with('\n') {
                        text.push('\n');
                    }
                    text.push_str("[stderr]\n");
                    text.push_str(&res.stderr);
                }
                if text.is_empty() {
                    text = format!("(exited with code {})", res.exit_code);
                }
                ToolOutput {
                    content: text,
                    is_error: res.exit_code != 0,
                    status: if res.exit_code == 0 {
                        "completed".into()
                    } else {
                        "failed".into()
                    },
                    exit_code: Some(res.exit_code),
                }
            }
            Err(pepsicode_execution::ProcessError::TimedOut(d)) => {
                ToolOutput::err("timed_out", format!("Command timed out after {d:?}"))
            }
            Err(e) => ToolOutput::err("error", e.to_string()),
        }
    }
}

struct TodoWriteTool;

#[async_trait]
impl Tool for TodoWriteTool {
    fn name(&self) -> &'static str {
        "todo_write"
    }
    fn description(&self) -> &'static str {
        "Update the session's structured todo checklist."
    }
    fn capability(&self) -> ToolCapability {
        ToolCapability::ReadOnly
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "todos": {"type": "array", "items": {"type": "object"}}
            },
            "required": ["todos"]
        })
    }

    async fn execute(&self, ctx: &ToolContext<'_>, input: Value) -> ToolOutput {
        let Some(items) = input.get("todos").and_then(Value::as_array) else {
            return ToolOutput::err("invalid_input", "todos must be an array");
        };
        let mut guard = ctx.todos.lock().expect("todos mutex poisoned");
        *guard = items.clone();
        ToolOutput::ok(format!("Updated {} todo items.", guard.len()))
    }
}

struct ExecutionStatusTool;

#[async_trait]
impl Tool for ExecutionStatusTool {
    fn name(&self) -> &'static str {
        "execution_status"
    }
    fn description(&self) -> &'static str {
        "Inspect unknown execution calls or reconcile a call with an explicit recovery revision."
    }
    fn capability(&self) -> ToolCapability {
        ToolCapability::ReadOnly
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["inspect", "reconcile"]},
                "call_id": {"type": "string"},
                "revision": {"type": "integer"},
                "outcome": {"type": "string", "enum": ["occurred", "not_occurred", "unknown"]},
                "note": {"type": "string"}
            },
            "required": ["action"]
        })
    }

    async fn execute(&self, ctx: &ToolContext<'_>, input: Value) -> ToolOutput {
        match input.get("action").and_then(Value::as_str) {
            Some("inspect") => ToolOutput::ok(
                serde_json::to_string_pretty(&ctx.scope.snapshot()).unwrap_or_default(),
            ),
            Some("reconcile") => {
                let (Some(call_id), Some(revision), Some(outcome_str)) = (
                    input.get("call_id").and_then(Value::as_str),
                    input.get("revision").and_then(Value::as_u64),
                    input.get("outcome").and_then(Value::as_str),
                ) else {
                    return ToolOutput::err(
                        "invalid_input",
                        "reconcile requires call_id, revision, and outcome",
                    );
                };
                let outcome = match outcome_str {
                    "occurred" => ReconcileOutcome::Occurred,
                    "not_occurred" => ReconcileOutcome::NotOccurred,
                    "unknown" => ReconcileOutcome::Unknown,
                    _ => return ToolOutput::err("invalid_input", "Invalid reconcile outcome"),
                };
                let note = input
                    .get("note")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                match ctx
                    .scope
                    .reconcile(call_id, revision, json!({"note": note}), outcome)
                {
                    Ok(()) => ToolOutput::ok(
                        serde_json::to_string_pretty(&ctx.scope.snapshot()).unwrap_or_default(),
                    ),
                    Err(e) => ToolOutput::err("blocked", e.to_string()),
                }
            }
            _ => ToolOutput::err("invalid_input", "action must be inspect or reconcile"),
        }
    }
}

struct ExitPlanModeTool;

#[async_trait]
impl Tool for ExitPlanModeTool {
    fn name(&self) -> &'static str {
        "exit_plan_mode"
    }
    fn description(&self) -> &'static str {
        "Exit Plan mode and return to Build mode."
    }
    fn capability(&self) -> ToolCapability {
        ToolCapability::ReadOnly
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {}
        })
    }

    async fn execute(&self, ctx: &ToolContext<'_>, _input: Value) -> ToolOutput {
        ctx.permissions.exit_plan_mode();
        ToolOutput::ok("Exited Plan mode; Build mode active.")
    }
}
