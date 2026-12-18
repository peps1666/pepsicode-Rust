//! Model Context Protocol (MCP) stdio & HTTP JSON-RPC 2.0 client + ToolRegistry adapter.
//!
//! Non-read-only MCP tool invocations require explicit `PermissionManager` approval
//! before dispatching network/process side effects (`docs/architecture/harness-boundaries.md`).

use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use crate::permissions::{ApprovalKind, ApprovalRequest};
use crate::tools::{Tool, ToolCapability, ToolContext, ToolOutput, ToolRegistry};

#[derive(Debug, Error)]
pub enum McpError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("MCP protocol error: {0}")]
    Protocol(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpToolInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(rename = "inputSchema", default = "default_schema")]
    pub input_schema: Value,
}

fn default_schema() -> Value {
    json!({"type": "object", "properties": {}})
}

#[derive(Debug, Clone)]
pub struct McpServerConfig {
    pub name: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    pub env: BTreeMap<String, String>,
    pub read_only_tools: BTreeSet<String>,
}

impl McpServerConfig {
    pub fn from_settings_entry(name: String, value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        let command = obj
            .get("command")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let url = obj
            .get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if command.is_none() && url.is_none() {
            return None;
        }
        let args = obj
            .get("args")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let env = obj
            .get("env")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let read_only_tools = obj
            .get("readOnlyTools")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            name,
            command,
            args,
            url,
            env,
            read_only_tools,
        })
    }
}

struct StdioTransport {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

enum Transport {
    Stdio(Box<Mutex<StdioTransport>>),
    Http {
        client: reqwest::Client,
        url: String,
    },
}

pub struct McpClient {
    server_name: String,
    transport: Transport,
    next_id: AtomicU64,
    read_only_tools: BTreeSet<String>,
}

impl McpClient {
    pub async fn connect(cfg: McpServerConfig) -> Result<Self, McpError> {
        let transport = if let Some(cmd) = cfg.command {
            let mut proc = Command::new(cmd);
            proc.args(&cfg.args)
                .envs(&cfg.env)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            #[cfg(windows)]
            {
                proc.creation_flags(0x0800_0000);
            }
            let mut child = proc.spawn()?;
            let stdin = child
                .stdin
                .take()
                .ok_or_else(|| McpError::Protocol("Failed to open MCP stdin".into()))?;
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| McpError::Protocol("Failed to open MCP stdout".into()))?;
            Transport::Stdio(Box::new(Mutex::new(StdioTransport {
                _child: child,
                stdin,
                stdout: BufReader::new(stdout),
            })))
        } else if let Some(url) = cfg.url {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()?;
            Transport::Http { client, url }
        } else {
            return Err(McpError::Protocol(
                "MCP server requires either command or url".into(),
            ));
        };

        let client = Self {
            server_name: cfg.name,
            transport,
            next_id: AtomicU64::new(1),
            read_only_tools: cfg.read_only_tools,
        };
        let _ = client
            .request(
                "initialize",
                json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {"name": "pepsicode-rust", "version": env!("CARGO_PKG_VERSION")}
                }),
            )
            .await?;
        Ok(client)
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::AcqRel);
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });

        let resp: Value = match &self.transport {
            Transport::Stdio(io) => {
                let mut guard = io.lock().await;
                let mut line = serde_json::to_string(&body)?;
                line.push('\n');
                guard.stdin.write_all(line.as_bytes()).await?;
                guard.stdin.flush().await?;

                let mut reply = String::new();
                loop {
                    reply.clear();
                    let n = guard.stdout.read_line(&mut reply).await?;
                    if n == 0 {
                        return Err(McpError::Protocol("MCP server closed stdout".into()));
                    }
                    if let Ok(parsed) = serde_json::from_str::<Value>(&reply)
                        && parsed.get("id").and_then(Value::as_u64) == Some(id)
                    {
                        break parsed;
                    }
                }
            }
            Transport::Http { client, url } => {
                let res = client.post(url).json(&body).send().await?;
                res.json::<Value>().await?
            }
        };

        if let Some(err) = resp.get("error") {
            return Err(McpError::Protocol(err.to_string()));
        }
        Ok(resp.get("result").cloned().unwrap_or(Value::Null))
    }

    pub async fn list_tools(&self) -> Result<Vec<McpToolInfo>, McpError> {
        let result = self.request("tools/list", json!({})).await?;
        let arr = result
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(arr
            .into_iter()
            .filter_map(|v| serde_json::from_value::<McpToolInfo>(v).ok())
            .collect())
    }

    pub async fn call_tool(&self, tool_name: &str, arguments: Value) -> Result<String, McpError> {
        let result = self
            .request(
                "tools/call",
                json!({
                    "name": tool_name,
                    "arguments": arguments
                }),
            )
            .await?;
        if let Some(content) = result.get("content").and_then(Value::as_array) {
            let texts: Vec<String> = content
                .iter()
                .filter_map(|b| {
                    b.get("text")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                })
                .collect();
            if !texts.is_empty() {
                return Ok(texts.join("\n"));
            }
        }
        Ok(serde_json::to_string_pretty(&result).unwrap_or_default())
    }

    pub fn is_read_only(&self, tool_name: &str) -> bool {
        self.read_only_tools.contains(tool_name)
    }

    pub fn server_name(&self) -> &str {
        &self.server_name
    }
}

/// Register all tools discovered from a connected `McpClient` into `ToolRegistry`.
pub async fn register_mcp_tools(
    client: Arc<McpClient>,
    registry: &mut ToolRegistry,
) -> Result<usize, McpError> {
    let tools = client.list_tools().await?;
    let count = tools.len();
    for info in tools {
        let registered_name: &'static str =
            Box::leak(format!("mcp__{}__{}", client.server_name(), info.name).into_boxed_str());
        let description: &'static str = Box::leak(info.description.clone().into_boxed_str());
        let read_only = client.is_read_only(&info.name);
        registry.register(Arc::new(McpToolBridge {
            registered_name,
            remote_name: info.name,
            description,
            schema: info.input_schema,
            read_only,
            client: Arc::clone(&client),
        }));
    }
    Ok(count)
}

struct McpToolBridge {
    registered_name: &'static str,
    remote_name: String,
    description: &'static str,
    schema: Value,
    read_only: bool,
    client: Arc<McpClient>,
}

#[async_trait]
impl Tool for McpToolBridge {
    fn name(&self) -> &'static str {
        self.registered_name
    }
    fn description(&self) -> &'static str {
        self.description
    }
    fn capability(&self) -> ToolCapability {
        if self.read_only {
            ToolCapability::ReadOnly
        } else {
            ToolCapability::External
        }
    }
    fn input_schema(&self) -> Value {
        self.schema.clone()
    }

    async fn execute(&self, ctx: &ToolContext<'_>, input: Value) -> ToolOutput {
        if !self.read_only {
            if ctx.scope.has_unknown() {
                return ToolOutput::err(
                    "blocked",
                    "Reconcile unknown operations before calling external MCP tools",
                );
            }
            let preview: String = serde_json::to_string(&input)
                .unwrap_or_default()
                .chars()
                .take(600)
                .collect();
            let outcome = ctx
                .permissions
                .check_external(ApprovalRequest {
                    id: uuid::Uuid::new_v4().simple().to_string(),
                    kind: ApprovalKind::External,
                    tool_name: self.registered_name.into(),
                    target: format!("{}:{}", self.client.server_name(), self.remote_name),
                    summary: format!("Invoke MCP tool {} with {}", self.remote_name, preview),
                    diff: None,
                    trace_id: ctx.scope.trace_id.clone(),
                })
                .await;
            if !outcome.allowed {
                return ToolOutput::err(
                    "blocked",
                    outcome.reason.unwrap_or_else(|| "MCP call denied".into()),
                );
            }
        }
        match self.client.call_tool(&self.remote_name, input).await {
            Ok(out) => ToolOutput::ok(out),
            Err(e) => ToolOutput::err("error", e.to_string()),
        }
    }
}
