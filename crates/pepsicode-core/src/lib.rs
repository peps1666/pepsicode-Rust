//! Core PepsiCode agent engine: permissions & Plan mode boundaries, Hooks v2,
//! context management & compaction, builtin tool registry (17 tools), MCP client,
//! sub-agent runner, and the streaming multi-step agent loop.

pub mod agent_loop;
pub mod context;
pub mod hooks;
pub mod mcp;
pub mod permissions;
pub mod subagent;
pub mod tools;
pub mod tools_extra;

pub use agent_loop::{
    AgentEvent, AgentLoopError, AgentTurnOptions, TurnOutcome, run_agent_turn_stream,
};
pub use context::{ContextManager, build_system_prompt};
pub use hooks::{HookDecision, HookEngine, HookEvent, HookRule};
pub use mcp::{McpClient, McpError, McpServerConfig, McpToolInfo, register_mcp_tools};
pub use permissions::{
    AccessMode, ApprovalBackend, ApprovalDecision, ApprovalKind, ApprovalOutcome, ApprovalRequest,
    AutoApproveBackend, DenyAllBackend, PermissionManager, PermissionMode,
};
pub use subagent::run_subagent;
pub use tools::{
    Tool, ToolCapability, ToolContext, ToolOutput, ToolRegistry, default_tool_registry,
};
