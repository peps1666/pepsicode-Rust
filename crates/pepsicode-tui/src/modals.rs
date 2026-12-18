//! Native PepsiCode TUI modals & overlays:
//! - Inline Permission Prompt (`◆ Action Required`) with word-level diff & feedback
//! - Session Resume Picker (`/resume`)
//! - Settings Picker (`/provider`, `/model`, `/effort`, `/permissions`)
//! - Provider Setup Wizard (`/provider add`)
//! - Right-hand Todo + Sub-Agent Sidebar & narrow-terminal status strip

use pepsicode_core::{ApprovalDecision, ApprovalKind, ApprovalRequest};
use pepsicode_session::SessionMetadata;
use serde_json::Value;

use crate::chrome::{center_box_frame, render_box, render_divider};
use crate::diff_render::colorize_unified_diff_block;
use crate::input::render_input_prompt;
use crate::text_layout::{paint_row, truncate_plain, wrap_text};
use crate::theme::{
    ACCENT, BOLD, BORDER, BORDER_ACTIVE, BRAND_LIME, BRIGHT_RED, BRIGHT_WHITE, BRIGHT_YELLOW, DIM,
    GREEN, HIGHLIGHT_BG, ICON_ARROW, ICON_PROMPT, PLAN_ACCENT, RESET, SUBTLE, TEXT, TEXT_FAINT,
    YELLOW,
};

// ---------------------------------------------------------------------------
// Inline Permission Prompt (replaces ONLY composer area)
// ---------------------------------------------------------------------------

pub struct PermissionChoice {
    pub key: &'static str,
    pub label: &'static str,
    pub decision: ApprovalDecision,
}

pub const PERMISSION_CHOICES: [PermissionChoice; 4] = [
    PermissionChoice {
        key: "1",
        label: "允许本次操作 (Allow once)",
        decision: ApprovalDecision::AllowOnce,
    },
    PermissionChoice {
        key: "2",
        label: "本会话同类自动允许 (Allow for session)",
        decision: ApprovalDecision::AllowSession,
    },
    PermissionChoice {
        key: "3",
        label: "本任务允许 (Allow for task)",
        decision: ApprovalDecision::AllowTask,
    },
    PermissionChoice {
        key: "4",
        label: "拒绝 (Deny)",
        decision: ApprovalDecision::Deny,
    },
];

pub struct PermissionModalState {
    pub request: ApprovalRequest,
    pub selected: usize,
    pub details_expanded: bool,
    pub details_scroll: usize,
    pub feedback_mode: bool,
    pub feedback_input: String,
}

impl PermissionModalState {
    pub fn new(request: ApprovalRequest) -> Self {
        let auto_expand = request.kind == ApprovalKind::Command;
        Self {
            request,
            selected: 0,
            details_expanded: auto_expand,
            details_scroll: 0,
            feedback_mode: false,
            feedback_input: String::new(),
        }
    }
}

pub fn render_permission_prompt(
    state: &PermissionModalState,
    cols: usize,
    rows: usize,
) -> Vec<String> {
    let width = cols.saturating_sub(1).max(8);
    let content_w = if width >= 10 { width - 4 } else { width };
    let is_command = state.request.kind == ApprovalKind::Command;
    let border_color = if is_command { YELLOW } else { BORDER_ACTIVE };
    let title_color = if is_command { YELLOW } else { ACCENT };

    let mut lines = Vec::new();

    let footer_hint = if state.feedback_mode {
        lines.push(format!(
            "{BRIGHT_YELLOW}{BOLD}{ICON_PROMPT} Provide reason for rejection:{RESET}"
        ));
        lines.push(format!(
            "  {BRAND_LIME}{ICON_PROMPT}{RESET} {}_",
            state.feedback_input
        ));
        lines.push(String::new());
        lines.push(format!("{SUBTLE}  Enter send · Esc cancel{RESET}"));
        format!("{SUBTLE}Enter 发送 · Esc 取消{RESET}")
    } else {
        lines.push(format!(
            "{BRIGHT_WHITE}{BOLD}{}{RESET}",
            state.request.summary
        ));
        lines.push(render_divider(content_w, ""));

        let mut detail_lines: Vec<String> = Vec::new();
        if !state.request.target.is_empty() {
            detail_lines.push(format!("{SUBTLE}target: {}{RESET}", state.request.target));
        }
        if let Some(diff) = &state.request.diff {
            detail_lines.extend(colorize_unified_diff_block(diff));
        }
        if !detail_lines.is_empty() {
            if !state.details_expanded && !is_command {
                lines.push(format!(
                    "{SUBTLE}  {ICON_ARROW} {} lines hidden · {RESET}{DIM}press 'v' or Ctrl+O to expand{RESET}",
                    detail_lines.len()
                ));
            } else {
                let max_vis = rows.saturating_sub(PERMISSION_CHOICES.len() + 10).max(3);
                let total = detail_lines.len();
                let start = state.details_scroll.min(total.saturating_sub(max_vis));
                let end = (start + max_vis).min(total);
                for dl in &detail_lines[start..end] {
                    lines.push(truncate_plain(dl, content_w));
                }
                if total > max_vis {
                    lines.push(format!(
                        "{SUBTLE}  ─── scroll {}/{total} (PgUp / PgDn) ───{RESET}",
                        start + 1
                    ));
                }
            }
            lines.push(String::new());
        }

        for (idx, choice) in PERMISSION_CHOICES.iter().enumerate() {
            if idx == state.selected {
                let row = format!(
                    "{ACCENT}{BOLD}{ICON_ARROW}{RESET} {ACCENT}[{}]{RESET} {BRIGHT_WHITE}{BOLD}{}{RESET}",
                    choice.key, choice.label
                );
                lines.push(paint_row(
                    &truncate_plain(&row, content_w),
                    content_w,
                    HIGHLIGHT_BG,
                ));
            } else {
                lines.push(format!(
                    "  {SUBTLE}[{}]{RESET} {TEXT}{}{RESET}",
                    choice.key, choice.label
                ));
            }
        }
        format!("{SUBTLE}↑/↓ 选择 · Enter 确认 · v/Ctrl+O 详情 · 1-4 快捷{RESET}")
    };

    let right_tag = if is_command {
        format!("{YELLOW}Command{RESET}")
    } else if state.request.kind == ApprovalKind::External {
        format!("{PLAN_ACCENT}External{RESET}")
    } else {
        format!("{SUBTLE}Permission{RESET}")
    };

    render_box(
        &lines,
        width,
        &format!("{title_color}◆ {BOLD}Action Required{RESET}"),
        &right_tag,
        &footer_hint,
        border_color,
    )
}

// ---------------------------------------------------------------------------
// Session Resume Picker (`/resume`)
// ---------------------------------------------------------------------------

pub struct ResumePickerState {
    pub sessions: Vec<SessionMetadata>,
    pub selected: usize,
}

pub fn render_resume_picker(picker: &ResumePickerState, cols: usize, rows: usize) -> Vec<String> {
    let width = cols.saturating_sub(2).clamp(8, 84);
    let compact = rows < 12 || width < 32;
    let content_w = if width >= 10 { width - 4 } else { width };

    let mut header = Vec::new();
    if !compact {
        header.push(format!(
            "{SUBTLE}选择一个本地保存的会话继续，或按 d 删除旧会话{RESET}"
        ));
        header.push(render_divider(content_w, ""));
    }
    let overhead = usize::from(width >= 10) * 2 + header.len();
    let visible_rows = (rows.saturating_sub(overhead) / 2).max(1);
    let selected = if picker.sessions.is_empty() {
        0
    } else {
        picker.selected.min(picker.sessions.len() - 1)
    };
    let start = selected
        .saturating_sub(visible_rows / 2)
        .min(picker.sessions.len().saturating_sub(visible_rows));
    let end = (start + visible_rows).min(picker.sessions.len());

    let mut body = header;
    if picker.sessions.is_empty() {
        body.push(format!("{SUBTLE}暂无已保存的会话。{RESET}"));
    } else {
        for (idx, session) in picker.sessions.iter().enumerate().take(end).skip(start) {
            let clean_first: String = session
                .first_message
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let title = truncate_plain(
                if clean_first.is_empty() {
                    "（待恢复的会话状态）"
                } else {
                    &clean_first
                },
                content_w.saturating_sub(2).max(4),
            );
            if idx == selected {
                let row = format!("{ACCENT}{BOLD}>{RESET} {BRIGHT_WHITE}{BOLD}{title}{RESET}");
                body.push(paint_row(
                    &truncate_plain(&row, content_w),
                    content_w,
                    HIGHLIGHT_BG,
                ));
            } else {
                body.push(format!("  {TEXT}{title}{RESET}"));
            }
            let sid_short = &session.session_id[..session.session_id.len().min(10)];
            body.push(format!(
                "  {SUBTLE}{sid_short} · {} 条消息 · {}{RESET}",
                session.message_count, session.workspace
            ));
        }
    }

    let counter = if picker.sessions.is_empty() {
        "0/0".to_string()
    } else {
        format!("{}/{}", selected + 1, picker.sessions.len())
    };
    let boxed = render_box(
        &body,
        width,
        &format!("{BRAND_LIME}◆ {BOLD}选择要继续的对话{RESET}"),
        &format!("{SUBTLE}{counter}{RESET}"),
        &format!("{SUBTLE}↑/↓ 选择 · Enter 继续 · d 删除 · Esc 取消{RESET}"),
        BORDER,
    );
    center_box_frame(&boxed, cols, rows)
}

// ---------------------------------------------------------------------------
// Settings Picker (`/provider`, `/model`, `/effort`, `/permissions`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsPickerKind {
    Provider,
    Model,
    Effort,
    Permissions,
}

#[derive(Debug, Clone)]
pub struct SettingOption {
    pub value: String,
    pub label: String,
    pub description: String,
}

pub struct SettingsPickerState {
    pub kind: SettingsPickerKind,
    pub provider_name: String,
    pub model_name: String,
    pub options: Vec<SettingOption>,
    pub current: String,
    pub selected: usize,
    pub persist: bool,
    pub notice: String,
    pub error: String,
}

pub fn render_settings_picker(
    picker: &SettingsPickerState,
    cols: usize,
    rows: usize,
) -> Vec<String> {
    let cols = cols.max(10);
    let rows = rows.max(5);
    let box_w = cols.saturating_sub(2).clamp(8, 86);
    let content_w = if box_w >= 10 { box_w - 4 } else { box_w };
    let compact = rows < 13 || box_w < 34;

    let title = match picker.kind {
        SettingsPickerKind::Provider => "选择服务商",
        SettingsPickerKind::Model => "选择模型",
        SettingsPickerKind::Effort => "选择思考强度",
        SettingsPickerKind::Permissions => "选择权限模式",
    };

    let mut header = Vec::new();
    if !compact {
        if !picker.provider_name.is_empty() {
            header.push(format!(
                "{TEXT_FAINT}服务商{RESET}  {TEXT}{}{RESET}",
                picker.provider_name
            ));
        }
        if picker.kind != SettingsPickerKind::Permissions {
            header.push(format!(
                "{TEXT_FAINT}当前模型{RESET}  {TEXT}{}{RESET}",
                picker.model_name
            ));
        }
        if !picker.error.is_empty() {
            for line in wrap_text(&picker.error, content_w).into_iter().take(2) {
                header.push(format!("{BRIGHT_RED}{line}{RESET}"));
            }
        } else if !picker.notice.is_empty() {
            for line in wrap_text(&picker.notice, content_w).into_iter().take(2) {
                header.push(format!("{YELLOW}{line}{RESET}"));
            }
        }
        if !header.is_empty() {
            header.push(render_divider(content_w, ""));
        }
    }

    let persist_state = if picker.persist {
        format!("{BRAND_LIME}{BOLD}开{RESET}")
    } else {
        format!("{SUBTLE}关{RESET}")
    };
    let (footer_rows, box_footer) = if picker.kind == SettingsPickerKind::Permissions {
        let fr = if !compact {
            vec![
                render_divider(content_w, ""),
                format!("{SUBTLE}√ 当前模式 · 选择后随当前会话保存{RESET}"),
            ]
        } else {
            Vec::new()
        };
        (
            fr,
            format!("{SUBTLE}↑/↓ 选择 · Enter 应用 · Esc 返回{RESET}"),
        )
    } else {
        let fr = if !compact {
            vec![
                render_divider(content_w, ""),
                format!(
                    "{TEXT_FAINT}保存为新会话默认：{RESET}{persist_state}  {SUBTLE}[s 切换] · 从下一轮对话生效{RESET}"
                ),
            ]
        } else {
            vec![format!(
                "{SUBTLE}默认:{RESET}{persist_state} {SUBTLE}[s]{RESET}"
            )]
        };
        (
            fr,
            format!("{SUBTLE}↑/↓ 选择 · Enter 应用 · s 持久化 · Esc 返回{RESET}"),
        )
    };

    let border_overhead = usize::from(box_w >= 10) * 2;
    let available =
        (rows.saturating_sub(border_overhead + header.len() + footer_rows.len()) / 2).max(1);
    let selected = if picker.options.is_empty() {
        0
    } else {
        picker.selected.min(picker.options.len() - 1)
    };
    let start = selected
        .saturating_sub(available / 2)
        .min(picker.options.len().saturating_sub(available));
    let end = (start + available).min(picker.options.len());

    let mut body = Vec::new();
    for (idx, opt) in picker.options.iter().enumerate().take(end).skip(start) {
        let is_sel = idx == selected;
        let is_cur = opt.value == picker.current;
        let value_tag = if picker.kind == SettingsPickerKind::Effort {
            format!("（{}）", opt.value)
        } else {
            String::new()
        };
        if is_sel {
            let badge = if is_cur {
                format!("  {BRAND_LIME}{BOLD}√ 当前{RESET}")
            } else {
                String::new()
            };
            let row = format!(
                "{ACCENT}{BOLD}>{RESET} {BRIGHT_WHITE}{BOLD}{}{RESET}{SUBTLE}{value_tag}{RESET}{badge}",
                opt.label
            );
            body.push(paint_row(
                &truncate_plain(&row, content_w),
                content_w,
                HIGHLIGHT_BG,
            ));
        } else {
            let badge = if is_cur {
                format!("  {BRAND_LIME}√ 当前{RESET}")
            } else {
                String::new()
            };
            let row = format!(
                "  {TEXT}{}{RESET}{SUBTLE}{value_tag}{RESET}{badge}",
                opt.label
            );
            body.push(truncate_plain(&row, content_w));
        }
        let desc = truncate_plain(&opt.description, content_w.saturating_sub(2).max(1));
        body.push(format!("  {SUBTLE}{desc}{RESET}"));
    }

    let mut all_lines = header;
    all_lines.extend(body);
    all_lines.extend(footer_rows);

    let counter = if picker.options.is_empty() {
        "0/0".to_string()
    } else {
        format!("{}/{}", selected + 1, picker.options.len())
    };
    let boxed = render_box(
        &all_lines,
        box_w,
        &format!("{BRAND_LIME}◆ {BOLD}{title}{RESET}"),
        &format!("{SUBTLE}{counter}{RESET}"),
        &box_footer,
        BORDER,
    );
    center_box_frame(&boxed, cols, rows)
}

// ---------------------------------------------------------------------------
// Provider Setup Wizard (`/provider add`)
// ---------------------------------------------------------------------------

pub const WIZARD_FIELDS: [&str; 6] = ["name", "baseUrl", "authType", "apiKey", "model", "review"];

pub struct ProviderWizardState {
    pub provider_id: String,
    pub step: usize,
    pub name: String,
    pub base_url: String,
    pub auth_type: String,
    pub api_key: String,
    pub model: String,
    pub text: String,
    pub cursor: usize,
    pub auth_selected: usize,
    pub error: String,
}

impl ProviderWizardState {
    pub fn new(provider_id: &str, default_name: &str, default_url: &str) -> Self {
        let mut w = Self {
            provider_id: provider_id.to_string(),
            step: 0,
            name: default_name.to_string(),
            base_url: default_url.to_string(),
            auth_type: "bearer".to_string(),
            api_key: String::new(),
            model: String::new(),
            text: String::new(),
            cursor: 0,
            auth_selected: 0,
            error: String::new(),
        };
        let initial_step = if provider_id == "custom" { 0 } else { 3 };
        w.move_to(initial_step);
        w
    }

    pub fn current_field(&self) -> &'static str {
        WIZARD_FIELDS[self.step]
    }

    pub fn move_to(&mut self, step: usize) {
        self.step = step.min(WIZARD_FIELDS.len() - 1);
        self.text = match self.current_field() {
            "name" => self.name.clone(),
            "baseUrl" => self.base_url.clone(),
            "apiKey" => self.api_key.clone(),
            "model" => self.model.clone(),
            _ => String::new(),
        };
        self.cursor = self.text.chars().count();
        self.auth_selected = usize::from(self.auth_type == "api_key");
        self.error.clear();
    }
}

pub fn render_provider_wizard(
    wizard: &ProviderWizardState,
    cols: usize,
    rows: usize,
) -> Vec<String> {
    let box_w = cols.saturating_sub(2).clamp(16, 84);
    let content_w = box_w.saturating_sub(4).max(8);
    let (label, help) = match wizard.current_field() {
        "name" => ("厂商名称", "给这家服务商起个容易识别的名字。"),
        "baseUrl" => ("API 地址", "填写 Anthropic Messages 兼容 Base URL。"),
        "authType" => ("鉴权方式", "按服务商文档选择 Bearer Token 或 x-api-key。"),
        "apiKey" => ("API Key", "输入已隐藏，不写入聊天记录或输入历史。"),
        "model" => (
            "默认模型 ID",
            "填写该厂商提供的模型 ID，例如 deepseek-chat。",
        ),
        _ => (
            "确认配置",
            "保存并使用：写入 ~/.pepsi-code/settings.json 并设为默认。",
        ),
    };

    let mut lines = vec![
        format!("{BRIGHT_WHITE}{BOLD}{label}{RESET}"),
        format!("{SUBTLE}{help}{RESET}"),
        render_divider(content_w, ""),
    ];

    match wizard.current_field() {
        "authType" => {
            for (idx, (val, desc)) in [
                ("bearer", "Authorization: Bearer <key>（多数兼容服务）"),
                ("api_key", "x-api-key: <key>（Anthropic 标准）"),
            ]
            .iter()
            .enumerate()
            {
                if idx == wizard.auth_selected {
                    let row = format!(
                        "{ACCENT}{BOLD}>{RESET} {BRIGHT_WHITE}{BOLD}{val}{RESET}  {TEXT}{desc}{RESET}"
                    );
                    lines.push(paint_row(
                        &truncate_plain(&row, content_w),
                        content_w,
                        HIGHLIGHT_BG,
                    ));
                } else {
                    lines.push(format!("  {TEXT}{val}{RESET}  {SUBTLE}{desc}{RESET}"));
                }
            }
        }
        "review" => {
            lines.push(format!(
                "{TEXT_FAINT}厂商{RESET}  {TEXT}{} ({}){RESET}",
                wizard.name, wizard.provider_id
            ));
            lines.push(format!(
                "{TEXT_FAINT}地址{RESET}  {TEXT}{}{RESET}",
                wizard.base_url
            ));
            lines.push(format!(
                "{TEXT_FAINT}鉴权{RESET}  {TEXT}{}{RESET}",
                wizard.auth_type
            ));
            lines.push(format!(
                "{TEXT_FAINT}密钥{RESET}  {GREEN}已填写（已隐藏）{RESET}"
            ));
            lines.push(format!(
                "{TEXT_FAINT}模型{RESET}  {TEXT}{}{RESET}",
                wizard.model
            ));
        }
        "apiKey" => {
            let masked = "•".repeat(wizard.text.chars().count());
            lines.push(render_input_prompt(
                &masked,
                wizard.cursor,
                content_w,
                "粘贴 API Key...",
            ));
        }
        _ => {
            lines.push(render_input_prompt(
                &wizard.text,
                wizard.cursor,
                content_w,
                "输入内容...",
            ));
        }
    }

    if !wizard.error.is_empty() {
        lines.push(String::new());
        lines.push(format!("{BRIGHT_RED}{}{RESET}", wizard.error));
    }

    let step_tag = format!("{}/{}", wizard.step + 1, WIZARD_FIELDS.len());
    let boxed = render_box(
        &lines,
        box_w,
        &format!("{BRAND_LIME}◆ {BOLD}配置模型服务商{RESET}"),
        &format!("{SUBTLE}{step_tag}{RESET}"),
        &format!("{SUBTLE}Enter 下一步/保存 · Alt+← 上一步 · Esc 取消{RESET}"),
        BORDER,
    );
    center_box_frame(&boxed, cols, rows)
}

// ---------------------------------------------------------------------------
// Right Sidebar & Narrow-Terminal Strip (`agent_panel.py`)
// ---------------------------------------------------------------------------

pub fn panel_width(cols: usize, height: usize) -> usize {
    if cols >= 110 && height >= 10 {
        (cols / 3).min(44)
    } else {
        0
    }
}

pub fn render_agent_panel(
    todos: &[Value],
    model_name: &str,
    session_id: &str,
    requests: u32,
    cost_usd: f64,
    width: usize,
    height: usize,
) -> Vec<String> {
    let mut lines = Vec::new();
    if !todos.is_empty() {
        let done = todos
            .iter()
            .filter(|t| t.get("status").and_then(Value::as_str) == Some("completed"))
            .count();
        let in_prog = todos
            .iter()
            .filter(|t| t.get("status").and_then(Value::as_str) == Some("in_progress"))
            .count();
        let mut summary = format!("{BRAND_LIME}{done}/{} 完成{RESET}", todos.len());
        if in_prog > 0 {
            summary.push_str(&format!(
                " {TEXT_FAINT}·{RESET} {YELLOW}{in_prog} 进行中{RESET}"
            ));
        }
        lines.push(format!(
            "{BRAND_LIME}◆{RESET} {BRIGHT_WHITE}{BOLD}Todo{RESET}  {summary}"
        ));
        for item in todos.iter().take(height.saturating_sub(7).max(1)) {
            let st = item
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("pending");
            let (color, icon, txt_style) = match st {
                "completed" => (BRAND_LIME, "✓", SUBTLE),
                "in_progress" => (YELLOW, "▸", BRIGHT_WHITE),
                _ => (SUBTLE, "○", TEXT),
            };
            let content = item
                .get("content")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("（未命名任务）");
            lines.push(truncate_plain(
                &format!("{color}{icon}{RESET} {txt_style}{content}{RESET}"),
                width,
            ));
        }
        if height >= 10 {
            lines.push(render_divider(width, ""));
        }
    } else {
        lines.push(format!(
            "{BRAND_LIME}◆{RESET} {BRIGHT_WHITE}{BOLD}侧边栏{RESET}"
        ));
        lines.push(format!("{TEXT_FAINT}Todo 与会话状态{RESET}"));
        if height >= 10 {
            lines.push(render_divider(width, ""));
        }
        lines.push(format!("{SUBTLE}暂无 Todo 或子 Agent{RESET}"));
    }

    if lines.len() + 4 < height {
        lines.push(String::new());
        lines.push(format!(
            "{BRAND_LIME}◆{RESET} {BRIGHT_WHITE}{BOLD}会话摘要{RESET}"
        ));
        lines.push(truncate_plain(
            &format!(
                "  {TEXT_FAINT}ID{RESET}   {SUBTLE}{}{RESET}",
                &session_id[..session_id.len().min(12)]
            ),
            width,
        ));
        lines.push(truncate_plain(
            &format!("  {TEXT_FAINT}模型{RESET} {TEXT}{model_name}{RESET}"),
            width,
        ));
        lines.push(truncate_plain(
            &format!("  {TEXT_FAINT}用量{RESET} {SUBTLE}{requests} req · ${cost_usd:.4}{RESET}"),
            width,
        ));
    }

    lines.truncate(height.saturating_sub(1));
    while lines.len() + 1 < height {
        lines.push(String::new());
    }
    lines.push(truncate_plain(
        &format!("{TEXT_FAINT}Ctrl+B 收起面板 · /panel auto{RESET}"),
        width,
    ));
    lines
        .into_iter()
        .take(height)
        .map(|l| truncate_plain(&l, width))
        .collect()
}

pub fn render_agent_strip(todos: &[Value], width: usize) -> Vec<String> {
    if todos.is_empty() {
        return Vec::new();
    }
    let done = todos
        .iter()
        .filter(|t| t.get("status").and_then(Value::as_str) == Some("completed"))
        .count();
    let current = todos
        .iter()
        .find(|t| t.get("status").and_then(Value::as_str) == Some("in_progress"))
        .or_else(|| {
            todos
                .iter()
                .find(|t| t.get("status").and_then(Value::as_str) != Some("completed"))
        })
        .or_else(|| todos.last());
    let cur_txt = current
        .and_then(|t| t.get("content").and_then(Value::as_str))
        .unwrap_or("");
    let line = format!(
        "  {BRAND_LIME}◆{RESET} {BOLD}Todo{RESET} {TEXT_FAINT}·{RESET} {BRAND_LIME}{done}/{}{RESET} {TEXT_FAINT}·{RESET} {SUBTLE}{cur_txt}{RESET}",
        todos.len()
    );
    vec![truncate_plain(&line, width)]
}
