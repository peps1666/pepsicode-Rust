# AGENTS.md

PepsiCode（Rust 版）是本地编程代理：Rust 内核单二进制供终端 TUI、Electron 桌面端、QQ 通道和 ACP v1 共用。
涉及权限、执行或恢复时阅读 `docs/architecture/harness-boundaries.md`。
本文件是项目工作约定，不高于运行环境中的系统、开发者和用户指令；具体权限以实际 Harness 配置和执行层判定为准。

## 任务与授权

- 根据用户指令、项目上下文和现有代码确定目标与完成条件；以用户目标为准，不擅自追求推测的长期目标，也不为通过测试降低需求标准。
- 在当前任务、工作区和权限模式允许的范围内，自主阅读代码、分析依赖、修改必要文件并运行相关检查；普通可恢复操作不逐步征求确认。
- 删除重要数据、读取或传出任务不需要的敏感凭据、修改生产环境、远程推送、创建或修改外部资源、扩大访问权限等高风险副作用，必须有明确授权。

## 工程与工具

- 共享执行规则放在 Rust 内核（`crates/pepsicode-core`、`crates/pepsicode-execution`）；修改时同步检查 TUI、WS Server、Electron 和 QQ 调用路径。
- 内置工具的文件、进程和外部服务副作用必须经过 `pepsicode-execution` 对应入口；权限、审批、Plan 模式、路径与预算限制由执行层强制约束，不能只靠提示词。
- 路径、进程、终端输入/渲染和编码需兼顾 Windows 与 POSIX。
- 修改协议、配置或会话格式时，同步保持与 `~/.pepsi-code/` 现有配置的兼容性。

## 验证与交付

仓库根目录的验证入口，按改动范围选用：

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

桌面端在 `pepsicode-client/` 执行 `npm test`、`npm run typecheck`、`npm run build`；后端打包检查 `npm run backend:build`。
QQ 通道在 `integrations/qq/` 执行 `npm test`。

只报告实际执行的检查；区分已验证事实、假设与未验证项。
