# PepsiCode (Rust)

PepsiCode 的纯 **Rust** 内核与终端 TUI 实现：单二进制同时提供交互式全屏 TUI、无头 CLI、WebSocket RPC 服务端（供 Electron 桌面端和 QQ 通道共用）以及 ACP v1 stdio 服务。

配置与会话目录 100% 兼容现有 `~/.pepsi-code/`（`settings.json`、`sessions/`、`history.json`）。

## 工作区结构

```text
.
├── Cargo.toml                  # Rust Workspace（8 个 crate）
├── crates/
│   ├── pepsicode-protocol/     # WS/JSON-RPC 协议信封、流式消息解析、Usage 类型
│   ├── pepsicode-config/       # 多服务商配置（DeepSeek/Kimi/GLM/Qwen/Custom）、权限/MCP 合并
│   ├── pepsicode-execution/    # 原子文件服务、进程超时控制、预算/取消作用域、恢复日志
│   ├── pepsicode-session/      # 会话持久化、前缀查找、旧版会话兼容迁移
│   ├── pepsicode-llm/          # Anthropic/兼容协议流式客户端、SSE 解码、thinking 签名、400 降级重试
│   ├── pepsicode-core/         # Agent 主循环、17 个内置工具、权限审批、子 Agent、MCP 客户端
│   ├── pepsicode-server/       # Axum WebSocket RPC 服务端与 ACP v1 stdio 适配器
│   ├── pepsicode-tui/          # 原生 ANSI 差分渲染全屏 TUI（鲨鱼海洋、Activity 折叠、内联审批、弹窗向导）
│   └── pepsicode-cli/          # 统一入口二进制 `pepsicode`
├── pepsicode-client/           # Electron + React 桌面客户端（默认使用 Rust 单文件后端）
├── integrations/qq/            # QQ OneBot 通道桥接（默认拉起 Rust 服务端）
├── scripts/                    # 纯 Node.js 桌面后端构建与打包脚本
└── docs/                       # 架构与使用文档
```

## 快速开始

### 1. 编译

需要 Rust 工具链（`rustc` / `cargo` 1.85+，推荐最新 stable）：

```bash
cargo build --release -p pepsicode-cli
```

编译产物位于 `target/release/pepsicode`（Windows 为 `target\release\pepsicode.exe`）。

### 2. 启动交互式 TUI

```bash
./target/release/pepsicode
# 或指定工作目录
./target/release/pepsicode --cwd /path/to/project
```

首次使用可在 TUI 内运行 `/provider` 或 `/provider add` 配置模型与密钥，或直接编辑 `~/.pepsi-code/settings.json`（参考 [settings.providers.example.json](settings.providers.example.json)）。

### 3. 其他运行模式

```bash
# 自检与配置诊断
./target/release/pepsicode --self-test
./target/release/pepsicode config check

# 无头单轮执行
./target/release/pepsicode run "总结当前仓库结构"

# 启动 WebSocket RPC 服务端（供 Electron / QQ 连接）
./target/release/pepsicode server --host 127.0.0.1 --port 8765

# 启动 ACP v1 stdio 服务
./target/release/pepsicode acp
```

### 4. Electron 桌面端与 QQ 通道

```bash
# 构建单文件 Rust 桌面后端（无需 Python）
cd pepsicode-client
npm install
npm run backend:build
npm run electron:dev

# QQ 通道
cd ../integrations/qq
npm install
npm test
```

## 开发与验证

```bash
# Rust 工作区检查与测试
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Electron 桌面端
cd pepsicode-client && npm test && npm run typecheck && npm run build

# QQ 通道
cd integrations/qq && npm test
```

## License

[MIT](LICENSE)
