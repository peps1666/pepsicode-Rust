//! WebSocket JSON-RPC server exposing the Rust PepsiCode core to the Electron
//! desktop client (`pepsicode-client`) and QQ bridge (`integrations/qq`).
//!
//! Speaks the exact wire envelope in `pepsicode-protocol` and prints
//! `pepsicode server listening on ws://127.0.0.1:<port>` on stdout once bound.

pub mod acp;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use pepsicode_config::{ConfigPaths, load_runtime_config, validate_config};
use pepsicode_core::{
    AccessMode, AgentEvent, AgentTurnOptions, ApprovalBackend, ApprovalDecision, ApprovalRequest,
    ContextManager, HookEngine, PermissionManager, ToolRegistry, run_agent_turn_stream,
};
use pepsicode_execution::{
    ExecutionJournal, ExecutionScope, FileSystemService, RequestBudget, execution_journal_dir,
};
use pepsicode_llm::{AnthropicConfig, AnthropicModelAdapter, AsyncModelAdapter};
use pepsicode_protocol::{
    ChatMessage, ERR_INTERNAL, ERR_INVALID_PARAMS, ERR_METHOD_NOT_FOUND, ERR_PARSE_ERROR, Envelope,
    Event, EventName, Request, RequestId, Response, RpcError, serialize_session_history,
};
use pepsicode_session::{SessionData, SessionStore};
use serde_json::{Map, Value, json};
use thiserror::Error;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{
    ErrorResponse, Request as WsRequest, Response as WsResponse,
};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

#[derive(Debug, Error)]
pub enum ServerError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Server configuration error: {0}")]
    Config(String),
}

#[derive(Clone)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub token: String,
    pub allowed_origins: HashSet<String>,
    pub paths: ConfigPaths,
    pub default_cwd: PathBuf,
    /// Optional custom model factory (used for offline testing with `MockModelAdapter`).
    pub model_override: Option<Arc<dyn AsyncModelAdapter>>,
}

impl ServerConfig {
    pub fn from_env(host: String, port: u16) -> Result<Self, ServerError> {
        let token = std::env::var("PEPSI_CODE_SERVER_TOKEN")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());

        let origins_raw = std::env::var("PEPSI_CODE_SERVER_ORIGINS")
            .unwrap_or_else(|_| r#"["null", "file://"]"#.to_string());
        let parsed: Vec<String> = serde_json::from_str(&origins_raw).map_err(|_| {
            ServerError::Config("PEPSI_CODE_SERVER_ORIGINS must be a JSON string array".into())
        })?;
        if parsed.iter().any(|o| o.is_empty() || o == "*") {
            return Err(ServerError::Config(
                "Server origins must be explicit non-wildcard strings".into(),
            ));
        }

        Ok(Self {
            host,
            port,
            token,
            allowed_origins: parsed.into_iter().collect(),
            paths: ConfigPaths::default_paths(),
            default_cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            model_override: None,
        })
    }
}

/// Bridges async `PermissionManager` prompts over WebSocket (`permission/request` -> `tool/approve`).
struct RemoteApprovalBridge {
    tx: mpsc::UnboundedSender<String>,
    pending: Mutex<HashMap<String, oneshot::Sender<ApprovalDecision>>>,
}

impl RemoteApprovalBridge {
    fn new(tx: mpsc::UnboundedSender<String>) -> Self {
        Self {
            tx,
            pending: Mutex::new(HashMap::new()),
        }
    }

    fn resolve(&self, prompt_id: &str, decision: ApprovalDecision) -> bool {
        if let Some(sender) = self
            .pending
            .lock()
            .expect("pending approvals lock poisoned")
            .remove(prompt_id)
        {
            let _ = sender.send(decision);
            true
        } else {
            false
        }
    }

    fn cancel_all(&self) {
        let drained: Vec<_> = self
            .pending
            .lock()
            .expect("pending approvals lock poisoned")
            .drain()
            .collect();
        for (_, sender) in drained {
            let _ = sender.send(ApprovalDecision::Deny);
        }
    }
}

#[async_trait]
impl ApprovalBackend for RemoteApprovalBridge {
    async fn prompt(&self, request: ApprovalRequest) -> ApprovalDecision {
        let (resp_tx, resp_rx) = oneshot::channel();
        self.pending
            .lock()
            .expect("pending approvals lock poisoned")
            .insert(request.id.clone(), resp_tx);

        let mut data = Map::new();
        data.insert("id".into(), json!(request.id));
        data.insert("kind".into(), json!(request.kind));
        data.insert("tool_name".into(), json!(request.tool_name));
        data.insert("target".into(), json!(request.target));
        data.insert("summary".into(), json!(request.summary));
        if let Some(diff) = request.diff {
            data.insert("diff".into(), json!(diff));
        }
        let env = Envelope::Event(Event::new(EventName::PermissionRequest, data));
        if let Ok(encoded) = serde_json::to_string(&env) {
            let _ = self.tx.send(encoded);
        }

        resp_rx.await.unwrap_or(ApprovalDecision::Deny)
    }
}

struct ActiveSession {
    cwd: PathBuf,
    session_data: SessionData,
    messages: Vec<ChatMessage>,
    permissions: Arc<PermissionManager>,
    fs: Arc<FileSystemService>,
    hooks: Arc<HookEngine>,
    context: ContextManager,
    registry: Arc<ToolRegistry>,
    todos: Arc<Mutex<Vec<Value>>>,
    scope: Arc<ExecutionScope>,
    model: Arc<dyn AsyncModelAdapter>,
    model_name: String,
    turn_running: bool,
}

impl ActiveSession {
    fn new(
        cwd: PathBuf,
        paths: ConfigPaths,
        bridge: Arc<RemoteApprovalBridge>,
        model_override: Option<Arc<dyn AsyncModelAdapter>>,
        existing: Option<SessionData>,
    ) -> Result<Self, String> {
        let env_map: BTreeMap<String, String> = std::env::vars().collect();
        let (model, model_name, max_requests, budget_limit): (
            Arc<dyn AsyncModelAdapter>,
            String,
            u32,
            Option<f64>,
        ) = if let Some(m) = model_override {
            let name = m.model_name().to_string();
            (m, name, 200, None)
        } else {
            let cfg = load_runtime_config(&paths, &cwd, &env_map).map_err(|e| e.to_string())?;
            let acfg = AnthropicConfig::from_runtime_config(&cfg);
            let adapter = AnthropicModelAdapter::new(acfg).map_err(|e| e.to_string())?;
            (
                Arc::new(adapter),
                cfg.model,
                cfg.model_request_limit,
                cfg.budget_limit_usd,
            )
        };

        let session_data = existing.unwrap_or_else(|| SessionData::new(cwd.display().to_string()));
        let messages: Vec<ChatMessage> = session_data
            .messages
            .iter()
            .filter_map(|v| serde_json::from_value(v.clone()).ok())
            .collect();

        let journal_dir = execution_journal_dir(&paths, &cwd);
        let journal = Arc::new(ExecutionJournal::new(
            journal_dir.join(format!("{}.jsonl", session_data.session_id)),
        ));
        let budget =
            RequestBudget::new(budget_limit, max_requests, 0).map_err(|e| e.to_string())?;
        let scope = Arc::new(ExecutionScope::new(&cwd, Some(budget), Some(journal), None));
        let permissions = Arc::new(PermissionManager::new(&cwd, bridge));
        if let Ok(am) = AccessMode::parse(&session_data.access_mode) {
            permissions.set_access_mode(am);
        }

        Ok(Self {
            cwd,
            session_data,
            messages,
            permissions,
            fs: Arc::new(FileSystemService::new(paths.clone())),
            hooks: Arc::new(HookEngine::default()),
            context: ContextManager::new(paths),
            registry: Arc::new(ToolRegistry::default()),
            todos: Arc::new(Mutex::new(Vec::new())),
            scope,
            model,
            model_name,
            turn_running: false,
        })
    }

    fn persist(&mut self, paths: &ConfigPaths) {
        self.session_data.messages = self
            .messages
            .iter()
            .filter_map(|m| serde_json::to_value(m).ok())
            .collect();
        self.session_data.access_mode = self.permissions.access_mode().as_str().into();
        self.session_data.permission_mode = self.permissions.mode().as_str().into();
        self.session_data.plan_file_path = self
            .permissions
            .plan_file_path()
            .map(|p| p.display().to_string());
        if let Value::Object(snap) = self.scope.snapshot() {
            self.session_data.execution_state = Some(snap);
        }
        let store = SessionStore::new(paths.clone());
        let _ = store.save_session(&mut self.session_data);
    }
}

/// Bind the TCP listener and return `(bound_addr, listener)` so callers/tests can inspect port 0.
pub async fn bind_server(config: &ServerConfig) -> Result<(SocketAddr, TcpListener), ServerError> {
    let listener = TcpListener::bind((config.host.as_str(), config.port)).await?;
    let addr = listener.local_addr()?;
    Ok((addr, listener))
}

/// Run the PepsiCode WebSocket JSON-RPC server until shutdown.
pub async fn serve(config: ServerConfig) -> Result<(), ServerError> {
    let (addr, listener) = bind_server(&config).await?;
    // Exact stdout marker parsed by `pepsicode-client/electron/backend-process.ts`.
    println!(
        "pepsicode server listening on ws://{}:{}",
        addr.ip(),
        addr.port()
    );
    let _ = std::io::stdout().flush();

    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    let shutdown_slot = Arc::new(Mutex::new(Some(shutdown_tx)));
    let shared_cfg = Arc::new(config);

    loop {
        tokio::select! {
            _ = &mut shutdown_rx => {
                break;
            }
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let cfg = Arc::clone(&shared_cfg);
                let sd = Arc::clone(&shutdown_slot);
                tokio::spawn(async move {
                    let _ = handle_connection(stream, cfg, sd).await;
                });
            }
        }
    }
    Ok(())
}

/// Constant-time byte slice equality check for token authentication.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn handle_connection(
    stream: TcpStream,
    config: Arc<ServerConfig>,
    shutdown_slot: Arc<Mutex<Option<oneshot::Sender<()>>>>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let allowed = config.allowed_origins.clone();
    let ws =
        tokio_tungstenite::accept_hdr_async(stream, move |req: &WsRequest, resp: WsResponse| {
            if let Some(origin_hdr) = req.headers().get("Origin")
                && let Ok(origin_str) = origin_hdr.to_str()
                && !allowed.contains(origin_str)
            {
                let mut err = ErrorResponse::new(Some("Origin not allowed".into()));
                *err.status_mut() = tokio_tungstenite::tungstenite::http::StatusCode::FORBIDDEN;
                return Err(err);
            }
            Ok(resp)
        })
        .await?;

    let (mut ws_sink, mut ws_stream) = ws.split();

    // 1. Authenticate first message within 10 seconds (`connection/auth`).
    let auth_frame = match tokio::time::timeout(Duration::from_secs(10), ws_stream.next()).await {
        Ok(Some(Ok(Message::Text(text)))) if text.len() <= 8192 => text,
        _ => {
            let _ = ws_sink
                .send(Message::Close(Some(CloseFrame {
                    code: CloseCode::Policy,
                    reason: "Connection authentication failed".into(),
                })))
                .await;
            return Ok(());
        }
    };

    let auth_req: Value = match serde_json::from_str(&auth_frame) {
        Ok(v) => v,
        Err(_) => {
            let _ = ws_sink
                .send(Message::Close(Some(CloseFrame {
                    code: CloseCode::Policy,
                    reason: "Connection authentication failed".into(),
                })))
                .await;
            return Ok(());
        }
    };

    let req_ok = auth_req.get("kind").and_then(Value::as_str) == Some("request")
        && auth_req.get("method").and_then(Value::as_str) == Some("connection/auth");
    let provided = auth_req
        .get("params")
        .and_then(|p| p.get("token"))
        .and_then(Value::as_str);

    if !req_ok || !provided.is_some_and(|p| constant_time_eq(p.as_bytes(), config.token.as_bytes()))
    {
        let _ = ws_sink
            .send(Message::Close(Some(CloseFrame {
                code: CloseCode::Policy,
                reason: "Connection authentication failed".into(),
            })))
            .await;
        return Ok(());
    }

    let auth_id = auth_req.get("id").cloned().unwrap_or_else(|| json!(0));
    let auth_reply = json!({
        "kind": "response",
        "id": auth_id,
        "result": {"authenticated": true}
    });
    ws_sink
        .send(Message::Text(auth_reply.to_string().into()))
        .await?;

    // Outbound message writer task
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        while let Some(text) = out_rx.recv().await {
            if ws_sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
        let _ = ws_sink.close().await;
    });

    // 2. Emit `connection/ready`
    let mut ready_data = Map::new();
    ready_data.insert(
        "cwd".into(),
        json!(config.default_cwd.display().to_string()),
    );
    ready_data.insert("version".into(), json!(env!("CARGO_PKG_VERSION")));
    ready_data.insert("build".into(), json!({"runtime": "rust"}));
    ready_data.insert("capabilities".into(), json!({"orchestration": 1}));
    send_event(&out_tx, EventName::ConnectionReady, ready_data);

    let bridge = Arc::new(RemoteApprovalBridge::new(out_tx.clone()));
    let session_slot: Arc<AsyncMutex<Option<ActiveSession>>> = Arc::new(AsyncMutex::new(None));

    // 3. Main RPC loop
    while let Some(frame) = ws_stream.next().await {
        let text = match frame {
            Ok(Message::Text(t)) => t,
            Ok(Message::Close(_)) => break,
            Ok(_) => continue,
            Err(_) => break,
        };

        let raw_val: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => {
                send_response(
                    &out_tx,
                    Response::err(
                        RequestId::Int(0),
                        RpcError::new(ERR_PARSE_ERROR, "Invalid JSON"),
                    ),
                );
                continue;
            }
        };

        let kind = raw_val
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("request");

        if kind == "response" {
            if let Some(prompt_id) = raw_val.get("id").and_then(|v| match v {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            }) {
                let decision_str = raw_val
                    .get("result")
                    .and_then(|r| r.get("decision"))
                    .and_then(Value::as_str)
                    .unwrap_or("deny");
                bridge.resolve(&prompt_id, ApprovalDecision::parse(decision_str));
            }
            continue;
        }

        let req: Request = match serde_json::from_value(raw_val) {
            Ok(r) => r,
            Err(e) => {
                send_response(
                    &out_tx,
                    Response::err(
                        RequestId::Int(0),
                        RpcError::new(ERR_INVALID_PARAMS, format!("Malformed request: {e}")),
                    ),
                );
                continue;
            }
        };
        let req_id = req.id.clone().unwrap_or(RequestId::Int(0));

        if req.method == "turn/run" {
            let prompt = req
                .params
                .get("prompt")
                .or_else(|| req.params.get("message"))
                .or_else(|| req.params.get("input"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if prompt.trim().is_empty() {
                send_response(
                    &out_tx,
                    Response::err(
                        req_id,
                        RpcError::new(ERR_INVALID_PARAMS, "turn/run requires a non-empty prompt"),
                    ),
                );
                continue;
            }

            let session_arc = Arc::clone(&session_slot);
            let out_turn = out_tx.clone();
            let paths_turn = config.paths.clone();
            tokio::spawn(async move {
                let result = run_turn_rpc(session_arc, &paths_turn, prompt, out_turn.clone()).await;
                match result {
                    Ok(val) => send_response(&out_turn, Response::ok(req_id, val)),
                    Err(err) => send_response(&out_turn, Response::err(req_id, err)),
                }
            });
            continue;
        }

        let response = dispatch_sync_rpc(
            req,
            req_id.clone(),
            &session_slot,
            &bridge,
            &config,
            &out_tx,
            &shutdown_slot,
        )
        .await;
        send_response(&out_tx, response);
    }

    bridge.cancel_all();
    session_slot.lock().await.take();
    drop(bridge);
    drop(out_tx);
    let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
    Ok(())
}

async fn run_turn_rpc(
    session_arc: Arc<AsyncMutex<Option<ActiveSession>>>,
    paths: &ConfigPaths,
    prompt: String,
    out_tx: mpsc::UnboundedSender<String>,
) -> Result<Value, RpcError> {
    let mut guard = session_arc.lock().await;
    let session = guard
        .as_mut()
        .ok_or_else(|| RpcError::new(ERR_INTERNAL, "Create or resume a session first"))?;
    if session.turn_running {
        return Err(RpcError::new(ERR_INTERNAL, "A turn is already running"));
    }
    session.turn_running = true;

    let model = Arc::clone(&session.model);
    let scope = Arc::clone(&session.scope);
    let fs = Arc::clone(&session.fs);
    let permissions = Arc::clone(&session.permissions);
    let hooks = Arc::clone(&session.hooks);
    let registry = Arc::clone(&session.registry);
    let todos = Arc::clone(&session.todos);

    let out_cb = out_tx.clone();
    let res = run_agent_turn_stream(
        model.as_ref(),
        &scope,
        &fs,
        &permissions,
        &hooks,
        &mut session.context,
        &registry,
        &todos,
        &mut session.messages,
        &prompt,
        &AgentTurnOptions::default(),
        move |ev| emit_agent_event(&out_cb, ev),
    )
    .await;

    session.turn_running = false;
    session.persist(paths);

    let mut saved_data = Map::new();
    saved_data.insert("session_id".into(), json!(session.session_data.session_id));
    send_event(&out_tx, EventName::SessionSaved, saved_data);

    match res {
        Ok(outcome) => Ok(json!({
            "content": outcome.final_text,
            "steps": outcome.steps,
            "usage": outcome.usage,
            "session_id": session.session_data.session_id,
        })),
        Err(e) => Err(RpcError::new(ERR_INTERNAL, e.to_string())),
    }
}

fn emit_agent_event(tx: &mpsc::UnboundedSender<String>, ev: AgentEvent) {
    match ev {
        AgentEvent::MessageStart => send_event(tx, EventName::MessageStart, Map::new()),
        AgentEvent::MessageDelta(delta) => {
            let mut m = Map::new();
            m.insert("delta".into(), json!(delta));
            send_event(tx, EventName::MessageDelta, m);
        }
        AgentEvent::MessageEnd { content, entry_id } => {
            let mut m = Map::new();
            m.insert("content".into(), json!(content));
            m.insert("entry_id".into(), json!(entry_id));
            send_event(tx, EventName::MessageEnd, m);
        }
        AgentEvent::ThinkingStart => send_event(tx, EventName::ThinkingStart, Map::new()),
        AgentEvent::ThinkingDelta(delta) => {
            let mut m = Map::new();
            m.insert("delta".into(), json!(delta));
            send_event(tx, EventName::ThinkingDelta, m);
        }
        AgentEvent::ThinkingEnd => send_event(tx, EventName::ThinkingEnd, Map::new()),
        AgentEvent::ToolCall {
            call_id,
            tool_name,
            input,
        } => {
            let mut m = Map::new();
            m.insert("call_id".into(), json!(call_id));
            m.insert("tool_name".into(), json!(tool_name));
            m.insert("tool_input".into(), input);
            send_event(tx, EventName::ToolCall, m);
        }
        AgentEvent::ToolResult {
            call_id,
            tool_name,
            content,
            is_error,
            status,
            duration_ms,
            exit_code,
        } => {
            let mut m = Map::new();
            m.insert("call_id".into(), json!(call_id));
            m.insert("tool_name".into(), json!(tool_name));
            m.insert("content".into(), json!(content));
            m.insert("is_error".into(), json!(is_error));
            m.insert("status".into(), json!(status));
            m.insert("duration_ms".into(), json!(duration_ms));
            if let Some(code) = exit_code {
                m.insert("exit_code".into(), json!(code));
            }
            send_event(tx, EventName::ToolResult, m);
        }
        AgentEvent::RequestRetry(retry) => {
            let mut m = Map::new();
            m.insert("retry".into(), retry);
            send_event(tx, EventName::RequestRetry, m);
        }
        AgentEvent::UsageUpdate(usage) => {
            let mut m = Map::new();
            m.insert("input_tokens".into(), json!(usage.input_tokens));
            m.insert("output_tokens".into(), json!(usage.output_tokens));
            m.insert("cache_read_tokens".into(), json!(usage.cache_read_tokens));
            m.insert("cache_write_tokens".into(), json!(usage.cache_write_tokens));
            send_event(tx, EventName::UsageUpdate, m);
        }
        AgentEvent::TurnEnd {
            final_text,
            steps,
            usage,
        } => {
            let mut m = Map::new();
            m.insert("content".into(), json!(final_text));
            m.insert("steps".into(), json!(steps));
            m.insert("usage".into(), json!(usage));
            send_event(tx, EventName::TurnEnd, m);
        }
    }
}

async fn dispatch_sync_rpc(
    req: Request,
    req_id: RequestId,
    session_slot: &Arc<AsyncMutex<Option<ActiveSession>>>,
    bridge: &Arc<RemoteApprovalBridge>,
    config: &Arc<ServerConfig>,
    out_tx: &mpsc::UnboundedSender<String>,
    shutdown_slot: &Arc<Mutex<Option<oneshot::Sender<()>>>>,
) -> Response {
    match req.method.as_str() {
        "status" => {
            let guard = session_slot.lock().await;
            let cwd = guard
                .as_ref()
                .map(|s| s.cwd.display().to_string())
                .unwrap_or_else(|| config.default_cwd.display().to_string());
            Response::ok(req_id, json!({"status": "ok", "cwd": cwd}))
        }
        "service/health" => Response::ok(
            req_id,
            json!({"status": "ok", "runtime": "rust", "version": env!("CARGO_PKG_VERSION")}),
        ),
        "service/status" => {
            let guard = session_slot.lock().await;
            let sessions: Vec<String> = guard
                .as_ref()
                .map(|s| vec![s.session_data.session_id.clone()])
                .unwrap_or_default();
            Response::ok(
                req_id,
                json!({
                    "generation": 1,
                    "execution_mode": "interactive",
                    "workspace": config.default_cwd.display().to_string(),
                    "sessions": sessions,
                    "shutdown_requested": false,
                    "health": {"status": "ok", "runtime": "rust", "version": env!("CARGO_PKG_VERSION")},
                }),
            )
        }
        "notifications/fetch" => Response::ok(req_id, json!({"notifications": [], "cursor": 0})),
        "session/delete" => {
            let session_id = req
                .params
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let store = SessionStore::new(config.paths.clone());
            match store.delete_session(session_id) {
                Ok(deleted) => Response::ok(
                    req_id,
                    json!({"deleted": deleted, "session_id": session_id}),
                ),
                Err(e) => Response::err(req_id, RpcError::new(ERR_INTERNAL, e.to_string())),
            }
        }
        "session/tree" => {
            let guard = session_slot.lock().await;
            let nodes: Vec<Value> = guard
                .as_ref()
                .map(|s| {
                    s.messages
                        .iter()
                        .enumerate()
                        .map(|(i, m)| {
                            json!({
                                "id": m.entry_id.clone().unwrap_or_else(|| format!("entry-{i}")),
                                "role": m.role,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Response::ok(req_id, json!({"nodes": nodes}))
        }
        "agent/snapshot" => {
            let guard = session_slot.lock().await;
            let sid = guard
                .as_ref()
                .map(|s| s.session_data.session_id.clone())
                .unwrap_or_default();
            Response::ok(
                req_id,
                json!({"session_id": sid, "sequence": 0, "agents": [], "active": []}),
            )
        }
        "context/query" => {
            let guard = session_slot.lock().await;
            let chars = guard
                .as_ref()
                .map(|s| ContextManager::estimate_chars(&s.messages))
                .unwrap_or(0);
            let archived = guard
                .as_ref()
                .map(|s| s.context.archived_count())
                .unwrap_or(0);
            Response::ok(
                req_id,
                json!({
                    "estimated_chars": chars,
                    "estimated_tokens": chars / 4,
                    "archived_messages": archived,
                }),
            )
        }
        "hooks/reload" => Response::ok(req_id, json!({"reloaded": true, "hooks": []})),
        "permissions/set_workspace_default" => {
            let mode = req
                .params
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("auto");
            Response::ok(req_id, json!({"workspace_default": mode}))
        }
        "service/shutdown" => {
            if let Some(tx) = shutdown_slot.lock().expect("shutdown lock poisoned").take() {
                let _ = tx.send(());
            }
            Response::ok(req_id, json!({"status": "shutting_down"}))
        }
        "session/list" => {
            let store = SessionStore::new(config.paths.clone());
            let sessions: Vec<Value> = store
                .list_sessions()
                .into_iter()
                .map(|s| {
                    json!({
                        "session_id": s.session_id,
                        "created_at": s.created_at,
                        "updated_at": s.updated_at,
                        "first_message": s.first_message,
                        "message_count": s.message_count,
                        "workspace": s.workspace,
                    })
                })
                .collect();
            Response::ok(req_id, json!({"sessions": sessions}))
        }
        "session/create" => {
            let cwd = req
                .params
                .get("cwd")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| config.default_cwd.clone());
            let profile = req
                .params
                .get("profile")
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_string();

            match ActiveSession::new(
                cwd,
                config.paths.clone(),
                Arc::clone(bridge),
                config.model_override.clone(),
                None,
            ) {
                Ok(mut active) => {
                    active.session_data.profile = profile.clone();
                    let payload = json!({
                        "session_id": active.session_data.session_id,
                        "cwd": active.cwd.display().to_string(),
                        "model": active.model_name,
                        "tools": active.registry.list_names(),
                        "permissions": active.permissions.summary(),
                        "access_mode": active.permissions.access_mode().as_str(),
                        "profile": profile,
                    });
                    *session_slot.lock().await = Some(active);
                    Response::ok(req_id, payload)
                }
                Err(e) => Response::err(req_id, RpcError::new(ERR_INTERNAL, e)),
            }
        }
        "session/resume" => {
            let session_id = req
                .params
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let store = SessionStore::new(config.paths.clone());
            match store.load_session(session_id) {
                Ok(loaded) => {
                    let cwd = if loaded.workspace.is_empty() {
                        config.default_cwd.clone()
                    } else {
                        PathBuf::from(&loaded.workspace)
                    };
                    let history = serialize_session_history(&loaded.messages);
                    match ActiveSession::new(
                        cwd,
                        config.paths.clone(),
                        Arc::clone(bridge),
                        config.model_override.clone(),
                        Some(loaded),
                    ) {
                        Ok(active) => {
                            let payload = json!({
                                "session_id": active.session_data.session_id,
                                "messages": active.messages.len(),
                                "message_count": active.messages.len(),
                                "history": history,
                                "workspace": active.cwd.display().to_string(),
                                "profile": active.session_data.profile,
                                "model": active.model_name,
                                "permission_mode": active.permissions.mode().as_str(),
                                "access_mode": active.permissions.access_mode().as_str(),
                                "plan_file": active.permissions.plan_file_path().map(|p| p.display().to_string()),
                            });
                            *session_slot.lock().await = Some(active);
                            Response::ok(req_id, payload)
                        }
                        Err(e) => Response::err(req_id, RpcError::new(ERR_INTERNAL, e)),
                    }
                }
                Err(e) => Response::err(req_id, RpcError::new(ERR_INVALID_PARAMS, e.to_string())),
            }
        }
        "session/detach" => {
            let mut guard = session_slot.lock().await;
            if let Some(s) = guard.take() {
                Response::ok(
                    req_id,
                    json!({"detached": true, "session_id": s.session_data.session_id}),
                )
            } else {
                Response::ok(req_id, json!({"detached": false}))
            }
        }
        "turn/cancel" => {
            let guard = session_slot.lock().await;
            if let Some(s) = guard.as_ref() {
                s.scope.cancellation.cancel();
            }
            bridge.cancel_all();
            Response::ok(req_id, json!({"cancelled": true}))
        }
        "tool/approve" => {
            let prompt_id = req.params.get("id").and_then(Value::as_str).unwrap_or("");
            let decision_str = req
                .params
                .get("decision")
                .and_then(Value::as_str)
                .unwrap_or("deny");
            let resolved = bridge.resolve(prompt_id, ApprovalDecision::parse(decision_str));
            Response::ok(req_id, json!({"resolved": resolved}))
        }
        "permissions/set" => {
            let mode_str = req.params.get("mode").and_then(Value::as_str).unwrap_or("");
            match AccessMode::parse(mode_str) {
                Ok(mode) => {
                    let mut guard = session_slot.lock().await;
                    if let Some(s) = guard.as_mut() {
                        s.permissions.set_access_mode(mode);
                        s.persist(&config.paths);
                    }
                    let mut ev = Map::new();
                    ev.insert("access_mode".into(), json!(mode.as_str()));
                    send_event(out_tx, EventName::PermissionsSettings, ev);
                    Response::ok(req_id, json!({"access_mode": mode.as_str()}))
                }
                Err(e) => Response::err(req_id, RpcError::new(ERR_INVALID_PARAMS, e)),
            }
        }
        "plan/enter" => {
            let mut guard = session_slot.lock().await;
            let Some(s) = guard.as_mut() else {
                return Response::err(req_id, RpcError::new(ERR_INTERNAL, "No active session"));
            };
            let plan_file = req
                .params
                .get("plan_file")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    config
                        .paths
                        .pepsi_code_dir
                        .join("plans")
                        .join(format!("{}.md", s.session_data.session_id))
                });
            s.permissions.enter_plan_mode(plan_file.clone());
            s.persist(&config.paths);
            Response::ok(
                req_id,
                json!({"permission_mode": "plan", "plan_file": plan_file.display().to_string()}),
            )
        }
        "plan/exit" | "plan/approve" => {
            let mut guard = session_slot.lock().await;
            if let Some(s) = guard.as_mut() {
                s.permissions.exit_plan_mode();
                s.persist(&config.paths);
            }
            Response::ok(req_id, json!({"permission_mode": "default"}))
        }
        "tools/list" => {
            let guard = session_slot.lock().await;
            let names = guard
                .as_ref()
                .map(|s| s.registry.list_names())
                .unwrap_or_else(|| ToolRegistry::default().list_names());
            Response::ok(req_id, json!({"tools": names}))
        }
        "commands/list" => Response::ok(
            req_id,
            json!({
                "commands": [
                    {"name": "/plan", "description": "Switch to Plan mode"},
                    {"name": "/build", "description": "Switch to Build mode"},
                    {"name": "/clear", "description": "Start a new conversation"},
                    {"name": "/panel", "description": "Toggle sidebar panel"},
                    {"name": "/sessions", "description": "List saved sessions"},
                    {"name": "/cost", "description": "Show token & cost usage"},
                ]
            }),
        ),
        "config/validate" => {
            let env_map: BTreeMap<String, String> = std::env::vars().collect();
            let (valid, errors) = validate_config(&config.paths, &config.default_cwd, &env_map);
            Response::ok(req_id, json!({"valid": valid, "errors": errors}))
        }
        "cost/query" => {
            let guard = session_slot.lock().await;
            let total_usd = guard
                .as_ref()
                .and_then(|s| s.scope.budget.as_ref())
                .map(|b| b.total_cost_usd())
                .unwrap_or(0.0);
            let requests = guard
                .as_ref()
                .and_then(|s| s.scope.budget.as_ref())
                .map(|b| b.requests_used())
                .unwrap_or(0);
            Response::ok(
                req_id,
                json!({"total_cost_usd": total_usd, "requests": requests}),
            )
        }
        "hooks/list" => {
            let guard = session_slot.lock().await;
            let rules = guard
                .as_ref()
                .map(|s| s.hooks.rules().to_vec())
                .unwrap_or_default();
            Response::ok(req_id, json!({"hooks": rules}))
        }
        "model/settings" => {
            let guard = session_slot.lock().await;
            let model = guard
                .as_ref()
                .map(|s| s.model_name.clone())
                .unwrap_or_else(|| "unset".into());
            Response::ok(req_id, json!({"model": model}))
        }
        other => Response::err(
            req_id,
            RpcError::new(ERR_METHOD_NOT_FOUND, format!("Method not found: {other}")),
        ),
    }
}

fn send_response(tx: &mpsc::UnboundedSender<String>, resp: Response) {
    if let Ok(encoded) = serde_json::to_string(&Envelope::Response(resp)) {
        let _ = tx.send(encoded);
    }
}

fn send_event(tx: &mpsc::UnboundedSender<String>, name: EventName, data: Map<String, Value>) {
    if let Ok(encoded) = serde_json::to_string(&Envelope::Event(Event::new(name, data))) {
        let _ = tx.send(encoded);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pepsicode_llm::MockModelAdapter;
    use pepsicode_protocol::{AgentStep, AgentStepType};
    use tempfile::TempDir;
    use tokio_tungstenite::connect_async;

    #[tokio::test]
    async fn authenticates_creates_session_and_streams_turn_over_websocket() {
        let tmp = TempDir::new().unwrap();
        let ws_dir = tmp.path().join("ws");
        std::fs::create_dir_all(&ws_dir).unwrap();
        let mock = Arc::new(MockModelAdapter::new(vec![AgentStep {
            step_type: AgentStepType::Assistant,
            content: "<final>Hello from Rust WS Server!</final>".into(),
            kind: None,
            calls: Vec::new(),
            content_kind: None,
            thinking_blocks: Vec::new(),
            diagnostics: None,
        }]));

        let cfg = ServerConfig {
            host: "127.0.0.1".into(),
            port: 0,
            token: "test-secret-token".into(),
            allowed_origins: ["null", "file://"].into_iter().map(String::from).collect(),
            paths: ConfigPaths::from_home(tmp.path().join("home")),
            default_cwd: ws_dir.clone(),
            model_override: Some(mock),
        };

        let (addr, listener) = bind_server(&cfg).await.unwrap();
        let shared_cfg = Arc::new(cfg);
        let sd = Arc::new(Mutex::new(None));
        let server_task = tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                let _ = handle_connection(stream, shared_cfg, sd).await;
            }
        });

        let url = format!("ws://127.0.0.1:{}", addr.port());
        let (mut ws, _) = connect_async(&url).await.unwrap();

        // 1. Authenticate
        ws.send(Message::Text(
            json!({
                "kind": "request",
                "id": 1,
                "method": "connection/auth",
                "params": {"token": "test-secret-token"}
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

        let auth_resp: Value =
            serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        assert_eq!(auth_resp["result"]["authenticated"], true);

        let ready_ev: Value =
            serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        assert_eq!(ready_ev["event"], "connection/ready");

        // 2. Create session
        ws.send(Message::Text(
            json!({
                "kind": "request",
                "id": 2,
                "method": "session/create",
                "params": {"cwd": ws_dir.display().to_string()}
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
        let create_resp: Value =
            serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        assert!(create_resp["result"]["session_id"].as_str().is_some());

        // 3. Run streaming turn
        ws.send(Message::Text(
            json!({
                "kind": "request",
                "id": 3,
                "method": "turn/run",
                "params": {"prompt": "say hi"}
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();

        let mut saw_delta = false;
        let mut saw_response = false;
        while !saw_response {
            let msg: Value =
                serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap())
                    .unwrap();
            if msg["kind"] == "event" && msg["event"] == "message/delta" {
                saw_delta = true;
            }
            if msg["kind"] == "response" && msg["id"] == 3 {
                assert_eq!(msg["result"]["content"], "Hello from Rust WS Server!");
                saw_response = true;
            }
        }
        assert!(saw_delta);
        let _ = ws.close(None).await;
        let _ = server_task.await;
    }
}
