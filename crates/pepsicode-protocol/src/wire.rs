//! WebSocket JSON-RPC envelope, method/event catalogs, error codes, and
//! desktop session timeline serialization.
//!
//! 1:1 wire compatible with `pepsicode/server/protocol.py`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::assistant_text::parse_assistant_text;

// Standard error codes (aligned with JSON-RPC 2.0 and protocol.py)
pub const ERR_PARSE_ERROR: i32 = -32700;
pub const ERR_INVALID_REQUEST: i32 = -32600;
pub const ERR_METHOD_NOT_FOUND: i32 = -32601;
pub const ERR_INVALID_PARAMS: i32 = -32602;
pub const ERR_INTERNAL: i32 = -32603;
pub const ERR_PERMISSION: i32 = -32000;
pub const ERR_NOT_READY: i32 = -32001;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    Int(i64),
    String(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(code: i32, message: impl Into<String>, data: Value) -> Self {
        Self {
            code,
            message: message.into(),
            data: Some(data),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<RequestId>,
    pub method: String,
    #[serde(default)]
    pub params: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub id: RequestId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    pub fn ok(id: RequestId, result: Value) -> Self {
        Self {
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: RequestId, error: RpcError) -> Self {
        Self {
            id,
            result: None,
            error: Some(error),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub event: String,
    #[serde(default)]
    pub data: Map<String, Value>,
}

impl Event {
    pub fn new(name: EventName, data: Map<String, Value>) -> Self {
        Self {
            event: name.as_str().to_string(),
            data,
        }
    }
}

/// Top-level JSON-RPC message envelope discriminated by `"kind"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Envelope {
    Request(Request),
    Response(Response),
    Event(Event),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RequestMethod {
    #[serde(rename = "connection/auth")]
    ConnectionAuth,
    #[serde(rename = "session/create")]
    SessionCreate,
    #[serde(rename = "session/list")]
    SessionList,
    #[serde(rename = "session/resume")]
    SessionResume,
    #[serde(rename = "session/delete")]
    SessionDelete,
    #[serde(rename = "session/tree")]
    SessionTree,
    #[serde(rename = "agent/snapshot")]
    AgentSnapshot,
    #[serde(rename = "agent/cancel")]
    AgentCancel,
    #[serde(rename = "session/checkout")]
    SessionCheckout,
    #[serde(rename = "session/detach")]
    SessionDetach,
    #[serde(rename = "session/events")]
    SessionEvents,
    #[serde(rename = "session/fork")]
    SessionFork,
    #[serde(rename = "session/clone")]
    SessionClone,
    #[serde(rename = "turn/regenerate")]
    TurnRegenerate,
    #[serde(rename = "turn/run")]
    TurnRun,
    #[serde(rename = "turn/cancel")]
    TurnCancel,
    #[serde(rename = "turn/enqueue")]
    TurnEnqueue,
    #[serde(rename = "turn/dequeue")]
    TurnDequeue,
    #[serde(rename = "tool/approve")]
    ToolApprove,
    #[serde(rename = "hooks/list")]
    HooksList,
    #[serde(rename = "hooks/reload")]
    HooksReload,
    #[serde(rename = "permissions/set")]
    PermissionsSet,
    #[serde(rename = "permissions/set_workspace_default")]
    PermissionsSetWorkspaceDefault,
    #[serde(rename = "plan/enter")]
    PlanEnter,
    #[serde(rename = "plan/exit")]
    PlanExit,
    #[serde(rename = "plan/approve")]
    PlanApprove,
    #[serde(rename = "cost/query")]
    CostQuery,
    #[serde(rename = "context/query")]
    ContextQuery,
    #[serde(rename = "tools/list")]
    ToolsList,
    #[serde(rename = "commands/list")]
    CommandsList,
    #[serde(rename = "config/validate")]
    ConfigValidate,
    #[serde(rename = "model/settings")]
    ModelSettings,
    #[serde(rename = "model/update")]
    ModelUpdate,
    #[serde(rename = "provider/probe")]
    ProviderProbe,
    #[serde(rename = "provider/save")]
    ProviderSave,
    #[serde(rename = "provider/cancel")]
    ProviderCancel,
    #[serde(rename = "service/health")]
    ServiceHealth,
    #[serde(rename = "service/status")]
    ServiceStatus,
    #[serde(rename = "service/rotate_token")]
    ServiceRotateToken,
    #[serde(rename = "service/shutdown")]
    ServiceShutdown,
    #[serde(rename = "notifications/fetch")]
    NotificationsFetch,
    #[serde(rename = "status")]
    Status,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EventName {
    #[serde(rename = "model/settings")]
    ModelSettings,
    #[serde(rename = "connection/ready")]
    ConnectionReady,
    #[serde(rename = "message/start")]
    MessageStart,
    #[serde(rename = "message/delta")]
    MessageDelta,
    #[serde(rename = "message/end")]
    MessageEnd,
    #[serde(rename = "thinking/start")]
    ThinkingStart,
    #[serde(rename = "thinking/delta")]
    ThinkingDelta,
    #[serde(rename = "thinking/end")]
    ThinkingEnd,
    #[serde(rename = "progress/message")]
    ProgressMessage,
    #[serde(rename = "tool/call")]
    ToolCall,
    #[serde(rename = "tool/result")]
    ToolResult,
    #[serde(rename = "request/retry")]
    RequestRetry,
    #[serde(rename = "verification/update")]
    VerificationUpdate,
    #[serde(rename = "permission/request")]
    PermissionRequest,
    #[serde(rename = "permission/withdrawn")]
    PermissionWithdrawn,
    #[serde(rename = "session/saved")]
    SessionSaved,
    #[serde(rename = "session/view")]
    SessionView,
    #[serde(rename = "agent/update")]
    AgentUpdate,
    #[serde(rename = "cost/update")]
    CostUpdate,
    #[serde(rename = "usage/update")]
    UsageUpdate,
    #[serde(rename = "permissions/settings")]
    PermissionsSettings,
    #[serde(rename = "service/notice")]
    ServiceNotice,
    #[serde(rename = "notification")]
    Notification,
    #[serde(rename = "turn/end")]
    TurnEnd,
    #[serde(rename = "input/queue")]
    InputQueue,
}

impl EventName {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ModelSettings => "model/settings",
            Self::ConnectionReady => "connection/ready",
            Self::MessageStart => "message/start",
            Self::MessageDelta => "message/delta",
            Self::MessageEnd => "message/end",
            Self::ThinkingStart => "thinking/start",
            Self::ThinkingDelta => "thinking/delta",
            Self::ThinkingEnd => "thinking/end",
            Self::ProgressMessage => "progress/message",
            Self::ToolCall => "tool/call",
            Self::ToolResult => "tool/result",
            Self::RequestRetry => "request/retry",
            Self::VerificationUpdate => "verification/update",
            Self::PermissionRequest => "permission/request",
            Self::PermissionWithdrawn => "permission/withdrawn",
            Self::SessionSaved => "session/saved",
            Self::SessionView => "session/view",
            Self::AgentUpdate => "agent/update",
            Self::CostUpdate => "cost/update",
            Self::UsageUpdate => "usage/update",
            Self::PermissionsSettings => "permissions/settings",
            Self::ServiceNotice => "service/notice",
            Self::Notification => "notification",
            Self::TurnEnd => "turn/end",
            Self::InputQueue => "input/queue",
        }
    }
}

fn value_as_string(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

/// Convert persisted agent messages into the desktop timeline contract.
///
/// Mirrors `pepsicode.server.protocol.serialize_session_history`.
pub fn serialize_session_history(messages: &[Value]) -> Vec<Value> {
    let mut history = Vec::new();
    for message in messages {
        let Some(obj) = message.as_object() else {
            continue;
        };
        if obj
            .get("internal")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        let Some(role) = obj.get("role").and_then(Value::as_str) else {
            continue;
        };
        if role == "system" {
            continue;
        }

        match role {
            "assistant_thinking" => {
                if let Some(blocks) = obj.get("blocks").and_then(Value::as_array) {
                    for block in blocks {
                        let Some(bobj) = block.as_object() else {
                            continue;
                        };
                        if bobj.get("type").and_then(Value::as_str) != Some("thinking") {
                            continue;
                        }
                        if let Some(content) = bobj.get("thinking").and_then(Value::as_str)
                            && !content.trim().is_empty()
                        {
                            history.push(json!({
                                "role": "thinking",
                                "content": content,
                            }));
                        }
                    }
                }
            }
            "user" | "assistant" => {
                let mut content = value_as_string(obj.get("content"));
                if role == "user"
                    && let Some(display) = obj.get("displayContent")
                    && !display.is_null()
                {
                    content = value_as_string(Some(display));
                }
                let is_error = obj.get("isError").and_then(Value::as_bool).unwrap_or(false);
                if role == "assistant" && !is_error {
                    content = parse_assistant_text(&content).0;
                }
                let mut item = Map::new();
                item.insert("role".into(), json!(role));
                item.insert("content".into(), json!(content));
                item.insert("is_error".into(), json!(is_error));
                item.insert(
                    "entry_id".into(),
                    obj.get("entryId").cloned().unwrap_or(Value::Null),
                );
                if let Some(task) = obj.get("task")
                    && task.is_object()
                {
                    item.insert("task".into(), task.clone());
                }
                if let Some(verification) = obj.get("verification")
                    && verification.is_object()
                {
                    item.insert("verification".into(), verification.clone());
                }
                history.push(Value::Object(item));
            }
            "assistant_progress" => {
                let raw = value_as_string(obj.get("content"));
                let (content, _) = parse_assistant_text(&raw);
                let mut item = Map::new();
                item.insert("role".into(), json!("progress"));
                item.insert("content".into(), json!(content));
                if let Some(activity_kind) = obj.get("activityKind")
                    && !activity_kind.is_null()
                    && activity_kind
                        .as_str()
                        .map(|s| !s.is_empty())
                        .unwrap_or(true)
                {
                    item.insert("activity_kind".into(), activity_kind.clone());
                    item.insert(
                        "retry".into(),
                        obj.get("retry").cloned().unwrap_or(Value::Null),
                    );
                }
                history.push(Value::Object(item));
            }
            "assistant_tool_call" => {
                let tool_name = obj
                    .get("toolName")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let mut item = Map::new();
                item.insert("role".into(), json!("tool_call"));
                item.insert("tool_name".into(), json!(tool_name));
                item.insert(
                    "tool_input".into(),
                    obj.get("input").cloned().unwrap_or(Value::Null),
                );
                if let Some(call_id) = obj.get("toolUseId").and_then(Value::as_str)
                    && !call_id.is_empty()
                {
                    item.insert("call_id".into(), json!(call_id));
                }
                history.push(Value::Object(item));
            }
            "tool_result" => {
                let tool_name = obj
                    .get("toolName")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                let is_error = obj.get("isError").and_then(Value::as_bool).unwrap_or(false);
                let mut item = Map::new();
                item.insert("role".into(), json!("tool_result"));
                item.insert("content".into(), json!(value_as_string(obj.get("content"))));
                item.insert("tool_name".into(), json!(tool_name));
                item.insert("is_error".into(), json!(is_error));
                for (key, wire) in [
                    ("toolUseId", "call_id"),
                    ("startedAt", "started_at"),
                    ("durationMs", "duration_ms"),
                    ("toolStatus", "status"),
                    ("exitCode", "exit_code"),
                ] {
                    if let Some(v) = obj.get(key)
                        && !v.is_null()
                    {
                        item.insert(wire.into(), v.clone());
                    }
                }
                history.push(Value::Object(item));
            }
            _ => {}
        }
    }
    history
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_roundtrip_matches_python_shape() {
        let req = Envelope::Request(Request {
            id: Some(RequestId::Int(42)),
            method: "session/list".into(),
            params: Map::new(),
        });
        let encoded = serde_json::to_value(&req).unwrap();
        assert_eq!(encoded["kind"], "request");
        assert_eq!(encoded["id"], 42);
        assert_eq!(encoded["method"], "session/list");
        let decoded: Envelope = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded, req);

        let resp = Envelope::Response(Response::err(
            RequestId::String("abc".into()),
            RpcError::new(ERR_METHOD_NOT_FOUND, "unknown method"),
        ));
        let encoded_resp = serde_json::to_value(&resp).unwrap();
        assert_eq!(encoded_resp["kind"], "response");
        assert_eq!(encoded_resp["error"]["code"], -32601);
        assert!(encoded_resp.get("result").is_none());
    }

    #[test]
    fn serialize_session_history_matches_desktop_contract() {
        let messages = vec![
            json!({"role": "system", "content": "sys"}),
            json!({"role": "user", "content": "raw", "displayContent": "shown", "entryId": "e1"}),
            json!({"role": "user", "content": "secret", "internal": true}),
            json!({"role": "assistant_thinking", "blocks": [{"type": "thinking", "thinking": "hmm"}]}),
            json!({"role": "assistant_tool_call", "toolName": "read_file", "toolUseId": "c1", "input": {"path": "a.rs"}}),
            json!({"role": "tool_result", "toolName": "read_file", "toolUseId": "c1", "content": "ok", "durationMs": 12, "exitCode": 0}),
            json!({"role": "assistant", "content": "<final>Done!</final>", "entryId": "e2"}),
        ];

        let timeline = serialize_session_history(&messages);
        assert_eq!(timeline.len(), 5);
        assert_eq!(timeline[0]["role"], "user");
        assert_eq!(timeline[0]["content"], "shown");
        assert_eq!(timeline[1]["role"], "thinking");
        assert_eq!(timeline[1]["content"], "hmm");
        assert_eq!(timeline[2]["role"], "tool_call");
        assert_eq!(timeline[2]["call_id"], "c1");
        assert_eq!(timeline[3]["role"], "tool_result");
        assert_eq!(timeline[3]["duration_ms"], 12);
        assert_eq!(timeline[4]["role"], "assistant");
        assert_eq!(timeline[4]["content"], "Done!");
    }
}
