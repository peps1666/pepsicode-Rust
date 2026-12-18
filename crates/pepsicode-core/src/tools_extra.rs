//! Extended builtin tools: `multi_edit`, `notebook_edit`, `file_tree`, `git`,
//! `web_fetch`, `web_search` (restricted Tavily endpoint), and `worktree`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use pepsicode_execution::{build_unified_diff, run_managed_process};
use serde_json::{Value, json};
use walkdir::WalkDir;

use crate::tools::{Tool, ToolCapability, ToolContext, ToolOutput, ToolRegistry};

pub fn register_extended_tools(reg: &mut ToolRegistry) {
    reg.register(Arc::new(MultiEditTool));
    reg.register(Arc::new(NotebookEditTool));
    reg.register(Arc::new(FileTreeTool));
    reg.register(Arc::new(GitTool));
    reg.register(Arc::new(WebFetchTool));
    reg.register(Arc::new(WebSearchTool));
    reg.register(Arc::new(WorktreeTool));
}

fn resolve_input_path(cwd: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

struct MultiEditTool;

#[async_trait]
impl Tool for MultiEditTool {
    fn name(&self) -> &'static str {
        "multi_edit"
    }
    fn description(&self) -> &'static str {
        "Apply multiple ordered text replacements to a single file atomically with one diff preview."
    }
    fn capability(&self) -> ToolCapability {
        ToolCapability::Mutating
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "edits": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "old_text": {"type": "string"},
                            "new_text": {"type": "string"}
                        },
                        "required": ["old_text", "new_text"]
                    }
                }
            },
            "required": ["path", "edits"]
        })
    }

    async fn execute(&self, ctx: &ToolContext<'_>, input: Value) -> ToolOutput {
        let (Some(path_str), Some(edits)) = (
            input.get("path").and_then(Value::as_str),
            input.get("edits").and_then(Value::as_array),
        ) else {
            return ToolOutput::err("invalid_input", "Missing required parameters: path, edits");
        };
        if edits.is_empty() {
            return ToolOutput::err("invalid_input", "edits array must not be empty");
        }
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

        let mut after = before.clone();
        for (idx, edit) in edits.iter().enumerate() {
            let (Some(old_t), Some(new_t)) = (
                edit.get("old_text").and_then(Value::as_str),
                edit.get("new_text").and_then(Value::as_str),
            ) else {
                return ToolOutput::err(
                    "invalid_input",
                    format!("Edit #{idx} requires old_text and new_text"),
                );
            };
            if !after.contains(old_t) {
                return ToolOutput::err(
                    "error",
                    format!("Edit #{idx}: old_text was not found in target file"),
                );
            }
            after = after.replacen(old_t, new_t, 1);
        }

        let diff = build_unified_diff(path_str, &before, &after);
        let outcome = ctx
            .permissions
            .check_edit(
                self.name(),
                &path,
                &format!("Multi-edit ({} changes) on {path_str}", edits.len()),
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

struct NotebookEditTool;

#[async_trait]
impl Tool for NotebookEditTool {
    fn name(&self) -> &'static str {
        "notebook_edit"
    }
    fn description(&self) -> &'static str {
        "Replace, insert, or delete a cell in a Jupyter .ipynb notebook atomically."
    }
    fn capability(&self) -> ToolCapability {
        ToolCapability::Mutating
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "cell_index": {"type": "integer", "minimum": 0},
                "action": {"type": "string", "enum": ["replace", "insert", "delete"]},
                "cell_type": {"type": "string", "enum": ["code", "markdown"]},
                "source": {"type": "string"}
            },
            "required": ["path", "cell_index", "action"]
        })
    }

    async fn execute(&self, ctx: &ToolContext<'_>, input: Value) -> ToolOutput {
        let (Some(path_str), Some(cell_idx), Some(action)) = (
            input.get("path").and_then(Value::as_str),
            input.get("cell_index").and_then(Value::as_u64),
            input.get("action").and_then(Value::as_str),
        ) else {
            return ToolOutput::err(
                "invalid_input",
                "Missing required parameters: path, cell_index, action",
            );
        };
        let path = resolve_input_path(ctx.cwd, path_str);
        let snap = match ctx.fs.snapshot(ctx.scope, &path) {
            Ok(s) => s,
            Err(e) => return ToolOutput::err("error", e.to_string()),
        };
        let before = match snap.text() {
            Ok(t) => t,
            Err(e) => return ToolOutput::err("error", format!("Invalid UTF-8: {e}")),
        };
        let mut nb: Value = match serde_json::from_str(&before) {
            Ok(v) => v,
            Err(e) => return ToolOutput::err("error", format!("Invalid notebook JSON: {e}")),
        };
        let Some(cells) = nb.get_mut("cells").and_then(Value::as_array_mut) else {
            return ToolOutput::err("error", "Notebook missing 'cells' array");
        };
        let idx = cell_idx as usize;
        match action {
            "replace" => {
                let Some(src) = input.get("source").and_then(Value::as_str) else {
                    return ToolOutput::err("invalid_input", "replace requires source");
                };
                if idx >= cells.len() {
                    return ToolOutput::err("invalid_input", "cell_index out of bounds");
                }
                let lines: Vec<Value> = src.lines().map(|l| json!(format!("{l}\n"))).collect();
                if let Some(obj) = cells[idx].as_object_mut() {
                    obj.insert("source".into(), Value::Array(lines));
                }
            }
            "insert" => {
                let src = input.get("source").and_then(Value::as_str).unwrap_or("");
                let ctype = input
                    .get("cell_type")
                    .and_then(Value::as_str)
                    .unwrap_or("code");
                let lines: Vec<Value> = src.lines().map(|l| json!(format!("{l}\n"))).collect();
                let cell = json!({
                    "cell_type": ctype,
                    "metadata": {},
                    "source": lines,
                });
                let pos = idx.min(cells.len());
                cells.insert(pos, cell);
            }
            "delete" => {
                if idx >= cells.len() {
                    return ToolOutput::err("invalid_input", "cell_index out of bounds");
                }
                cells.remove(idx);
            }
            _ => return ToolOutput::err("invalid_input", "action must be replace|insert|delete"),
        }

        let after = serde_json::to_string_pretty(&nb).unwrap_or_default() + "\n";
        let diff = build_unified_diff(path_str, &before, &after);
        let outcome = ctx
            .permissions
            .check_edit(
                self.name(),
                &path,
                &format!("Notebook {action} cell #{idx} in {path_str}"),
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
            Ok(_) => ToolOutput::ok(format!("Notebook updated ({action} cell #{idx}).")),
            Err(e) => ToolOutput::err("error", e.to_string()),
        }
    }
}

struct FileTreeTool;

#[async_trait]
impl Tool for FileTreeTool {
    fn name(&self) -> &'static str {
        "file_tree"
    }
    fn description(&self) -> &'static str {
        "Render a compact indented directory tree of the workspace."
    }
    fn capability(&self) -> ToolCapability {
        ToolCapability::ReadOnly
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string"},
                "max_depth": {"type": "integer", "minimum": 1, "maximum": 8}
            }
        })
    }

    async fn execute(&self, ctx: &ToolContext<'_>, input: Value) -> ToolOutput {
        let base = input
            .get("path")
            .and_then(Value::as_str)
            .map(|p| resolve_input_path(ctx.cwd, p))
            .unwrap_or_else(|| ctx.cwd.to_path_buf());
        let max_depth = input.get("max_depth").and_then(Value::as_u64).unwrap_or(3) as usize;
        let mut lines = vec![format!("{}/", base.display())];
        for entry in WalkDir::new(&base)
            .max_depth(max_depth)
            .sort_by_file_name()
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
            if entry.depth() == 0 {
                continue;
            }
            let indent = "  ".repeat(entry.depth() - 1);
            let name = entry.file_name().to_string_lossy();
            let suffix = if entry.file_type().is_dir() { "/" } else { "" };
            lines.push(format!("{indent}- {name}{suffix}"));
            if lines.len() >= 250 {
                lines.push("... (truncated at 250 lines)".into());
                break;
            }
        }
        ToolOutput::ok(lines.join("\n"))
    }
}

struct GitTool;

#[async_trait]
impl Tool for GitTool {
    fn name(&self) -> &'static str {
        "git"
    }
    fn description(&self) -> &'static str {
        "Run structured git subcommands (status, diff, log, branch, commit) through the execution boundary."
    }
    fn capability(&self) -> ToolCapability {
        ToolCapability::Process
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "subcommand": {"type": "string", "enum": ["status", "diff", "log", "branch", "commit"]},
                "args": {"type": "array", "items": {"type": "string"}}
            },
            "required": ["subcommand"]
        })
    }

    async fn execute(&self, ctx: &ToolContext<'_>, input: Value) -> ToolOutput {
        let Some(sub) = input.get("subcommand").and_then(Value::as_str) else {
            return ToolOutput::err("invalid_input", "Missing subcommand");
        };
        let mut argv = vec!["git".to_string(), sub.to_string()];
        if let Some(extra) = input.get("args").and_then(Value::as_array) {
            argv.extend(
                extra
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string),
            );
        }
        let outcome = ctx
            .permissions
            .check_command(&argv, ctx.cwd, &ctx.scope.task_id)
            .await;
        if !outcome.allowed {
            return ToolOutput::err(
                "blocked",
                outcome.reason.unwrap_or_else(|| "Permission denied".into()),
            );
        }
        match run_managed_process(
            ctx.scope,
            &argv,
            ctx.cwd,
            None,
            Some(Duration::from_secs(30)),
        ) {
            Ok(res) => ToolOutput {
                content: if res.stdout.is_empty() {
                    res.stderr
                } else {
                    res.stdout
                },
                is_error: res.exit_code != 0,
                status: if res.exit_code == 0 {
                    "completed".into()
                } else {
                    "failed".into()
                },
                exit_code: Some(res.exit_code),
            },
            Err(e) => ToolOutput::err("error", e.to_string()),
        }
    }
}

struct WebFetchTool;

#[async_trait]
impl Tool for WebFetchTool {
    fn name(&self) -> &'static str {
        "web_fetch"
    }
    fn description(&self) -> &'static str {
        "Fetch a public HTTP/HTTPS URL (GET only) with bounded response size."
    }
    fn capability(&self) -> ToolCapability {
        ToolCapability::ReadOnly
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": {"type": "string"}
            },
            "required": ["url"]
        })
    }

    async fn execute(&self, ctx: &ToolContext<'_>, input: Value) -> ToolOutput {
        if let Err(e) = ctx.scope.check_cancelled() {
            return ToolOutput::err("cancelled", e.to_string());
        }
        let Some(url) = input.get("url").and_then(Value::as_str) else {
            return ToolOutput::err("invalid_input", "Missing url");
        };
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return ToolOutput::err("blocked", "Only http:// and https:// URLs are allowed");
        }
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
        {
            Ok(c) => c,
            Err(e) => return ToolOutput::err("error", e.to_string()),
        };
        match client.get(url).send().await {
            Ok(resp) => {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                let bounded: String = body.chars().take(12_000).collect();
                if status.is_success() {
                    ToolOutput::ok(bounded)
                } else {
                    ToolOutput::err("error", format!("HTTP {status}: {bounded}"))
                }
            }
            Err(e) => ToolOutput::err("error", e.to_string()),
        }
    }
}

struct WebSearchTool;

#[async_trait]
impl Tool for WebSearchTool {
    fn name(&self) -> &'static str {
        "web_search"
    }
    fn description(&self) -> &'static str {
        "Run a Tavily web search via fixed HTTPS endpoint (no redirects, no auth logging)."
    }
    fn capability(&self) -> ToolCapability {
        ToolCapability::ReadOnly
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string"},
                "max_results": {"type": "integer", "minimum": 1, "maximum": 10}
            },
            "required": ["query"]
        })
    }

    async fn execute(&self, ctx: &ToolContext<'_>, input: Value) -> ToolOutput {
        if let Err(e) = ctx.scope.check_cancelled() {
            return ToolOutput::err("cancelled", e.to_string());
        }
        let Some(query) = input.get("query").and_then(Value::as_str) else {
            return ToolOutput::err("invalid_input", "Missing query");
        };
        let Ok(api_key) = std::env::var("TAVILY_API_KEY") else {
            return ToolOutput::err("error", "TAVILY_API_KEY is not configured");
        };
        if api_key.trim().is_empty() {
            return ToolOutput::err("error", "TAVILY_API_KEY is empty");
        }
        let max_results = input
            .get("max_results")
            .and_then(Value::as_u64)
            .unwrap_or(5);
        // Fixed HTTPS target with redirect disabled per harness-boundaries.md
        let client = match reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(20))
            .build()
        {
            Ok(c) => c,
            Err(e) => return ToolOutput::err("error", e.to_string()),
        };
        let payload = json!({
            "api_key": api_key,
            "query": query,
            "max_results": max_results
        });
        match client
            .post("https://api.tavily.com/search")
            .json(&payload)
            .send()
            .await
        {
            Ok(resp) => {
                let status = resp.status();
                let text = resp.text().await.unwrap_or_default();
                if status.is_success() {
                    ToolOutput::ok(text)
                } else {
                    ToolOutput::err("error", format!("Tavily HTTP {status}"))
                }
            }
            Err(e) => ToolOutput::err("error", e.to_string()),
        }
    }
}

struct WorktreeTool;

#[async_trait]
impl Tool for WorktreeTool {
    fn name(&self) -> &'static str {
        "worktree"
    }
    fn description(&self) -> &'static str {
        "List, create, or remove Git worktrees in the current repository."
    }
    fn capability(&self) -> ToolCapability {
        ToolCapability::Process
    }
    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["list", "add", "remove"]},
                "path": {"type": "string"},
                "branch": {"type": "string"}
            },
            "required": ["action"]
        })
    }

    async fn execute(&self, ctx: &ToolContext<'_>, input: Value) -> ToolOutput {
        let Some(action) = input.get("action").and_then(Value::as_str) else {
            return ToolOutput::err("invalid_input", "Missing action");
        };
        let mut argv = vec![
            "git".to_string(),
            "worktree".to_string(),
            action.to_string(),
        ];
        match action {
            "list" => argv.push("--porcelain".into()),
            "add" => {
                let Some(path) = input.get("path").and_then(Value::as_str) else {
                    return ToolOutput::err("invalid_input", "worktree add requires path");
                };
                if let Some(branch) = input.get("branch").and_then(Value::as_str) {
                    argv.extend(["-b".into(), branch.into()]);
                }
                argv.push(path.into());
            }
            "remove" => {
                let Some(path) = input.get("path").and_then(Value::as_str) else {
                    return ToolOutput::err("invalid_input", "worktree remove requires path");
                };
                argv.push(path.into());
            }
            _ => return ToolOutput::err("invalid_input", "action must be list|add|remove"),
        }
        let outcome = ctx
            .permissions
            .check_command(&argv, ctx.cwd, &ctx.scope.task_id)
            .await;
        if !outcome.allowed {
            return ToolOutput::err(
                "blocked",
                outcome.reason.unwrap_or_else(|| "Permission denied".into()),
            );
        }
        match run_managed_process(
            ctx.scope,
            &argv,
            ctx.cwd,
            None,
            Some(Duration::from_secs(30)),
        ) {
            Ok(res) => ToolOutput {
                content: if res.stdout.is_empty() {
                    res.stderr
                } else {
                    res.stdout
                },
                is_error: res.exit_code != 0,
                status: if res.exit_code == 0 {
                    "completed".into()
                } else {
                    "failed".into()
                },
                exit_code: Some(res.exit_code),
            },
            Err(e) => ToolOutput::err("error", e.to_string()),
        }
    }
}
