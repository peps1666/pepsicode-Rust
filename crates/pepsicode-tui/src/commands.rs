//! Complete PepsiCode slash command catalog matching `pepsicode/cli/cli_commands.py`.

use crate::chrome::SlashMenuEntry;

#[derive(Debug, Clone, Copy)]
pub struct SlashCommandDef {
    pub name: &'static str,
    pub usage: &'static str,
    pub description: &'static str,
    pub category: &'static str,
}

pub const SLASH_COMMANDS: &[SlashCommandDef] = &[
    // Session
    SlashCommandDef {
        name: "/help",
        usage: "/help",
        description: "显示全部可用斜杠命令",
        category: "Session",
    },
    SlashCommandDef {
        name: "/exit",
        usage: "/exit",
        description: "退出 PepsiCode",
        category: "Session",
    },
    SlashCommandDef {
        name: "/clear",
        usage: "/clear",
        description: "清空当前对话并开始新会话",
        category: "Session",
    },
    SlashCommandDef {
        name: "/history",
        usage: "/history",
        description: "显示最近输入历史",
        category: "Session",
    },
    SlashCommandDef {
        name: "/plan",
        usage: "/plan [task]",
        description: "进入只读 Plan 模式",
        category: "Session",
    },
    SlashCommandDef {
        name: "/build",
        usage: "/build",
        description: "切回 Build 构建模式",
        category: "Session",
    },
    SlashCommandDef {
        name: "/resume",
        usage: "/resume",
        description: "选择并恢复已保存的会话",
        category: "Session",
    },
    SlashCommandDef {
        name: "/panel",
        usage: "/panel [on|off|auto]",
        description: "切换右侧面板（Todo 与会话状态）",
        category: "Session",
    },
    SlashCommandDef {
        name: "/transcript-save",
        usage: "/transcript-save <path>",
        description: "导出当前对话记录到文本文件",
        category: "Session",
    },
    SlashCommandDef {
        name: "/queue",
        usage: "/queue <message>",
        description: "在执行中追加后续排队消息",
        category: "Session",
    },
    // Status & Settings
    SlashCommandDef {
        name: "/provider",
        usage: "/provider",
        description: "选择模型服务商，支持添加自定义厂商",
        category: "Status",
    },
    SlashCommandDef {
        name: "/provider",
        usage: "/provider add",
        description: "逐步配置自定义厂商：地址、Key、模型",
        category: "Status",
    },
    SlashCommandDef {
        name: "/model",
        usage: "/model",
        description: "查看或切换当前模型",
        category: "Status",
    },
    SlashCommandDef {
        name: "/effort",
        usage: "/effort",
        description: "选择思考强度，查看所有档位与当前值",
        category: "Status",
    },
    SlashCommandDef {
        name: "/permissions",
        usage: "/permissions",
        description: "选择权限模式（ask / auto / full_access）",
        category: "Status",
    },
    SlashCommandDef {
        name: "/status",
        usage: "/status",
        description: "显示当前运行状态摘要",
        category: "Status",
    },
    SlashCommandDef {
        name: "/cost",
        usage: "/cost",
        description: "显示 Token 用量与费用估算",
        category: "Status",
    },
    SlashCommandDef {
        name: "/context",
        usage: "/context",
        description: "显示上下文窗口占用与压缩统计",
        category: "Status",
    },
    SlashCommandDef {
        name: "/tasks",
        usage: "/tasks",
        description: "显示当前 Todo 任务清单",
        category: "Status",
    },
    SlashCommandDef {
        name: "/config",
        usage: "/config",
        description: "运行配置诊断（脱敏显示）",
        category: "Status",
    },
    SlashCommandDef {
        name: "/config-paths",
        usage: "/config-paths",
        description: "显示配置文件与会话目录路径",
        category: "Status",
    },
    // Tools & Files
    SlashCommandDef {
        name: "/tools",
        usage: "/tools",
        description: "列出当前内核可用内置工具",
        category: "Tools",
    },
    SlashCommandDef {
        name: "/hooks",
        usage: "/hooks",
        description: "查看已加载的 Hooks v2 规则",
        category: "Tools",
    },
    SlashCommandDef {
        name: "/mcp",
        usage: "/mcp",
        description: "显示已配置的 MCP 服务器列表",
        category: "Tools",
    },
    SlashCommandDef {
        name: "/ls",
        usage: "/ls [path]",
        description: "列出目录文件",
        category: "Files",
    },
    SlashCommandDef {
        name: "/grep",
        usage: "/grep <pattern> [path]",
        description: "正则搜索工作区文本",
        category: "Files",
    },
    SlashCommandDef {
        name: "/read",
        usage: "/read <path>",
        description: "直接读取文件内容",
        category: "Files",
    },
    SlashCommandDef {
        name: "/cmd",
        usage: "/cmd <command>",
        description: "经由执行边界运行本地命令",
        category: "Files",
    },
    SlashCommandDef {
        name: "/worktree",
        usage: "/worktree",
        description: "列出当前 Git worktree",
        category: "Worktree",
    },
];

pub fn matching_slash_commands(input: &str) -> Vec<&'static SlashCommandDef> {
    if !input.starts_with('/') {
        return Vec::new();
    }
    if input == "/" {
        return SLASH_COMMANDS.iter().collect();
    }
    SLASH_COMMANDS
        .iter()
        .filter(|cmd| cmd.usage.starts_with(input) || cmd.name.starts_with(input))
        .collect()
}

pub fn to_menu_entries<'a>(cmds: &[&'a SlashCommandDef]) -> Vec<SlashMenuEntry<'a>> {
    cmds.iter()
        .map(|c| SlashMenuEntry {
            usage: c.usage,
            description: c.description,
        })
        .collect()
}

pub fn format_help_markdown() -> String {
    let mut out = String::from("### 可用斜杠命令\n\n| 命令 | 说明 |\n| --- | --- |\n");
    for cmd in SLASH_COMMANDS {
        out.push_str(&format!("| `{}` | {} |\n", cmd.usage, cmd.description));
    }
    out.push_str("\n**快捷键**：`Tab` 切换 Plan/Build 或补全命令 · `Ctrl+O` 折叠/展开 Activity · `Ctrl+B` 切换右侧边栏 · `Shift+Enter`/`Alt+Enter` 换行 · `PgUp`/`PgDn`/滚轮翻页 · `Ctrl+C` 停止/双击退出");
    out
}
