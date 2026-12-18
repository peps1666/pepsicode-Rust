//! Wire protocol types, chat message schema, assistant text decoding, and
//! desktop timeline serialization for PepsiCode.
//!
//! Keeps 1:1 wire compatibility with `pepsicode/server/protocol.py`,
//! `pepsicode/types.py`, and `pepsicode/llm/assistant_text.py`.

pub mod assistant_text;
pub mod messages;
pub mod wire;

pub use assistant_text::{AssistantKind, AssistantTextStream, parse_assistant_text};
pub use messages::{
    AgentStep, AgentStepType, ChatMessage, ChatRole, ProviderThinkingBlock, StepDiagnostics,
    StreamToken, ToolCall, Usage,
};
pub use wire::{
    ERR_INTERNAL, ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_NOT_READY,
    ERR_PARSE_ERROR, ERR_PERMISSION, Envelope, Event, EventName, Request, RequestId, RequestMethod,
    Response, RpcError, serialize_session_history,
};
