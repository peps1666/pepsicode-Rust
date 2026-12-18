# PepsiCode Rust 重构架构与里程碑状态

本文档记录 PepsiCode 从 Python（5.3 万行）向 Rust 单二进制（内核 + WebSocket 服务端 + 全屏 TUI）重构的 Crate 边界、兼容性契约和交付状态。

## 核心目标

1. **单二进制分发与极致冷启动**：编译产出单个原生二进制 `pepsicode`（直接运行进入全屏 TUI，`pepsicode serve` 或 `pepsicode --port <port>` 作为 Electron 桌面端与 QQ 通道的 WebSocket 后端），彻底替代 PyInstaller 打包目录（见 `scripts/build_rust_desktop_backend.py`）。
2. **严格保持对外契约兼容**：
   - 兼容 `pepsicode/server/protocol.py` 的 WebSocket JSON-RPC 协议、`connection/auth` 常量时间鉴权与 `pepsicode server listening on ws://127.0.0.1:<port>` 就绪行。
   - 兼容 `~/.pepsi-code/settings.json`、`~/.claude/settings.json`、`.mcp.json`、`~/.pepsi-code/sessions/*.json`、`~/.pepsi-code/sessions_index.json` 与 `~/.pepsi-code/executions/<workspace-hash>/*.jsonl`。
3. **编译期强化 Harness 执行边界**（见 [harness-boundaries.md](harness-boundaries.md)）：
   - 所有副作用经过 `pepsicode-execution` 与 `PermissionManager` 入口（SHA-256 读版本 CAS、跨进程 OS 文件锁、原子落盘、Windows Job Object 进程树终止、Windows `.cmd/.bat` 控制字符拦截、Plan 模式强边界、JSONL WAL 崩溃恢复与修订号核对）。

## Workspace Crate 结构（`rust/`）

| Crate | 职责 | 对应 Python 模块 | 状态 |
| --- | --- | --- | --- |
| `pepsicode-protocol` | WS JSON-RPC 信封、42 个 RPC 方法/25 个事件枚举、消息/流式 Token、助手文本解码、桌面时间线序列化 | `server/protocol.py`, `types.py`, `llm/assistant_text.py` | 已实现 + 单元测试 |
| `pepsicode-config` | 配置路径、分层合并、Provider 隔离、Orchestration/Service 严格校验、原子 JSON 写盘 | `config.py`, `atomic_io.py` | 已实现 + 单元测试 |
| `pepsicode-execution` | JSONL WAL 与断尾恢复、`RequestBudget`/`CostTracker`、`ExecutionScope` 父子取消与 CAS 核对、原子文件系统与 OS 锁、Windows `.cmd` 安全解析与 Job Object 进程树控制 | `execution/*`, `subprocess_utils.py`, `llm/cost_tracker.py` | 已实现 + 单元测试 |
| `pepsicode-session` | 会话 JSON 持久化、`sessions_index.json` 跨进程加锁更新、前缀 ID 解析、旧 `access_mode` 迁移 | `core/session.py`, `core/session_recovery.py` | 已实现 + 单元测试 |
| `pepsicode-llm` | Anthropic Messages 编码、400 `max_tokens` 阶梯降档、上下文溢出识别、真实 `reqwest` + `rustls` SSE 流式客户端与重试、`MockModelAdapter` | `llm/*` | 已实现 + 单元测试 |
| `pepsicode-core` | 权限/Plan 模式强边界、Hooks v2 同步拦截、上下文压缩与大输出落盘、10 个内置工具注册表、异步流式 Agent 主循环 | `core/*`, `tools/*`, `permissions.py`, `context/*`, `hooks/*` | 已实现 + 端到端单测 |
| `pepsicode-server` | WebSocket JSON-RPC 服务端、Origin/Token 鉴权、远程审批桥接（`permission/request` ↔ `tool/approve`）、异步流式 `turn/run` | `server/*` | 已实现 + 真 WS 端到端测试 |
| `pepsicode-tui` | `ratatui` + `crossterm` 全屏终端界面、10 FPS 鲨鱼首页动画、`Ctrl+B` 右侧边栏、交互式审批弹窗、斜杠命令 | `tui/*`, `branding.py` | 已实现 + 渲染单测 |
| `pepsicode-cli` | 统一单二进制入口 `pepsicode`（默认 TUI、`serve` / `--port`、`run`、`config check`、`sessions list`、`--self-test`） | `main.py`, `cli/*` | 已实现 + Release 验证 |

## 后续可选扩展（增量补齐，不阻塞当前运行）

- 完整 MCP 客户端传输（stdio / Streamable HTTP）与 ACP stdio IDE 服务端
- 多 Worker Git Worktree 编排器与 M3 常驻服务守护进程（GitHub Connector / 事件回放游标）
- 扩展工具集（`multi_edit`、`notebook_edit`、`git` 专用工具、`web_fetch`、`web_search`、LSP 代码智能）
- 确认端到端桌面端与 QQ 通道切换验收后，再移除旧 Python 实现
