//! Full-screen PepsiCode TUI — 1:1 visual and functional Rust port of `pepsicode/tui/`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event as CEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    self, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use pepsicode_config::{
    ConfigPaths, RuntimeConfig, atomic_write_json, format_config_diagnostic, load_runtime_config,
    merge_settings, read_json_object,
};
use pepsicode_core::{
    AccessMode, AgentEvent, AgentTurnOptions, ApprovalBackend, ApprovalDecision, ApprovalRequest,
    ContextManager, HookEngine, PermissionManager, PermissionMode, ToolContext, ToolRegistry,
    run_agent_turn_stream,
};
use pepsicode_execution::{
    ExecutionJournal, ExecutionScope, FileSystemService, RequestBudget, execution_journal_dir,
};
use pepsicode_llm::{AnthropicConfig, AnthropicModelAdapter, AsyncModelAdapter};
use pepsicode_protocol::{ChatMessage, ChatRole, Usage};
use pepsicode_session::{SessionData, SessionStore};
use serde_json::{Map, Value, json};
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};

use crate::chrome::{
    FrameRenderer, render_box, render_progress_bar, render_slash_menu, spinner_char,
};
use crate::commands::{format_help_markdown, matching_slash_commands, to_menu_entries};
use crate::idle_sharks::{
    FRAME_INTERVAL_SECS, can_render as sharks_can_render, compose_ocean, sharks_enabled,
};
use crate::input::{
    char_to_byte, move_cursor_vertical, render_input_prompt, render_multiline_input,
};
use crate::modals::{
    PERMISSION_CHOICES, PermissionModalState, ProviderWizardState, ResumePickerState,
    SettingOption, SettingsPickerKind, SettingsPickerState, WIZARD_FIELDS, panel_width,
    render_agent_panel, render_agent_strip, render_permission_prompt, render_provider_wizard,
    render_resume_picker, render_settings_picker,
};
use crate::text_layout::{pad_plain, paint_row, string_display_width, style_path, truncate_plain};
use crate::theme::{
    ACCENT, BOLD, BORDER, BRAND_LIME, BRAND_LIME_DIM, BRIGHT_CYAN, BRIGHT_WHITE, CYAN,
    HOME_WORDMARK, PLAN_ACCENT, RESET, SUBTLE, SURFACE_BG, TEXT, TEXT_FAINT, YELLOW,
};
use crate::transcript::{EntryKind, EntryStatus, TranscriptEntry, render_stream_transcript};

#[derive(Debug, Error)]
pub enum TuiError {
    #[error("Terminal I/O error: {0}")]
    Io(#[from] io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidebarMode {
    Auto,
    Open,
    Closed,
}

struct PendingApproval {
    modal: PermissionModalState,
    responder: oneshot::Sender<ApprovalDecision>,
}

enum UiSignal {
    Agent(AgentEvent),
    TurnError(String),
    TurnFinished,
    ApprovalPrompt(ApprovalRequest, oneshot::Sender<ApprovalDecision>),
}

struct TuiApprovalBackend {
    tx: mpsc::UnboundedSender<UiSignal>,
}

#[async_trait]
impl ApprovalBackend for TuiApprovalBackend {
    async fn prompt(&self, request: ApprovalRequest) -> ApprovalDecision {
        let (resp_tx, resp_rx) = oneshot::channel();
        let _ = self.tx.send(UiSignal::ApprovalPrompt(request, resp_tx));
        resp_rx.await.unwrap_or(ApprovalDecision::Deny)
    }
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(
            stdout,
            EnterAlternateScreen,
            Hide,
            EnableMouseCapture,
            EnableBracketedPaste
        )?;
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(
            stdout,
            DisableBracketedPaste,
            DisableMouseCapture,
            Show,
            LeaveAlternateScreen
        );
    }
}

struct AppState {
    cwd: PathBuf,
    paths: ConfigPaths,
    runtime_cfg: Option<RuntimeConfig>,
    model_name: String,
    effort: String,
    config_notice: Option<String>,
    session_data: SessionData,
    messages: Arc<tokio::sync::Mutex<Vec<ChatMessage>>>,
    transcript: Vec<TranscriptEntry>,
    next_entry_id: usize,
    streaming_entry_id: Option<usize>,
    thinking_entry_id: Option<usize>,
    tool_entry_ids: HashMap<String, usize>,
    expanded_activity_groups: HashSet<usize>,
    activity_header_rows: HashMap<usize, usize>,
    finished_group_ids: Vec<usize>,
    input: String,
    cursor_char: usize,
    composer_scroll_row: usize,
    composer_prompt_width: usize,
    selected_slash_index: usize,
    history: Vec<String>,
    history_index: usize,
    history_draft: String,
    pending_inputs: VecDeque<String>,
    scroll_offset: usize,
    transcript_total_lines: usize,
    transcript_view_height: usize,
    sidebar_mode: SidebarMode,
    is_busy: bool,
    active_tool: Option<String>,
    animation_frame: usize,
    last_spinner_tick: Instant,
    last_shark_tick: Instant,
    started_at: Instant,
    exit_requested_at: Option<Instant>,
    total_usage: Usage,
    latest_context_tokens: u64,
    latest_cache_read_tokens: u64,
    latest_cache_input_tokens: u64,
    context_window_tokens: usize,
    pending_approval: Option<PendingApproval>,
    resume_picker: Option<ResumePickerState>,
    settings_picker: Option<SettingsPickerState>,
    provider_wizard: Option<ProviderWizardState>,
    permissions: Arc<PermissionManager>,
    fs: Arc<FileSystemService>,
    hooks: Arc<HookEngine>,
    registry: Arc<ToolRegistry>,
    todos: Arc<Mutex<Vec<Value>>>,
    scope: Arc<ExecutionScope>,
    model: Option<Arc<dyn AsyncModelAdapter>>,
    signal_tx: mpsc::UnboundedSender<UiSignal>,
    dirty: bool,
    urgent_dirty: bool,
    last_draw: Instant,
}

impl AppState {
    fn new(cwd: PathBuf, paths: ConfigPaths, signal_tx: mpsc::UnboundedSender<UiSignal>) -> Self {
        let env_map: BTreeMap<String, String> = std::env::vars().collect();
        let (runtime_cfg, model, model_name, effort, config_notice, max_requests, budget_limit) =
            match load_runtime_config(&paths, &cwd, &env_map) {
                Ok(cfg) => {
                    let acfg = AnthropicConfig::from_runtime_config(&cfg);
                    let mname = cfg.model.clone();
                    let reff = cfg.reasoning_effort.clone();
                    let max_r = cfg.model_request_limit;
                    let b_lim = cfg.budget_limit_usd;
                    match AnthropicModelAdapter::new(acfg) {
                        Ok(adapter) => (
                            Some(cfg),
                            Some(Arc::new(adapter) as Arc<dyn AsyncModelAdapter>),
                            mname,
                            reff,
                            None,
                            max_r,
                            b_lim,
                        ),
                        Err(e) => (
                            Some(cfg),
                            None,
                            mname,
                            reff,
                            Some(format!("{e}  （运行 /provider 配置模型）")),
                            max_r,
                            b_lim,
                        ),
                    }
                }
                Err(e) => (
                    None,
                    None,
                    "unconfigured".into(),
                    "default".into(),
                    Some(format!("{e}  （运行 /provider 配置模型）")),
                    200,
                    None,
                ),
            };

        let history = load_prompt_history(&paths);
        let history_index = history.len();
        let session_data = SessionData::new(cwd.display().to_string());
        let journal = Arc::new(ExecutionJournal::new(
            execution_journal_dir(&paths, &cwd).join(format!("{}.jsonl", session_data.session_id)),
        ));
        let budget = RequestBudget::new(budget_limit, max_requests, 0).ok();
        let scope = Arc::new(ExecutionScope::new(&cwd, budget, Some(journal), None));
        let backend = Arc::new(TuiApprovalBackend {
            tx: signal_tx.clone(),
        });
        let permissions = Arc::new(PermissionManager::new(&cwd, backend));

        let now = Instant::now();
        Self {
            cwd,
            paths: paths.clone(),
            runtime_cfg,
            model_name,
            effort,
            config_notice,
            session_data,
            messages: Arc::new(tokio::sync::Mutex::new(Vec::new())),
            transcript: Vec::new(),
            next_entry_id: 1,
            streaming_entry_id: None,
            thinking_entry_id: None,
            tool_entry_ids: HashMap::new(),
            expanded_activity_groups: HashSet::new(),
            activity_header_rows: HashMap::new(),
            finished_group_ids: Vec::new(),
            input: String::new(),
            cursor_char: 0,
            composer_scroll_row: 0,
            composer_prompt_width: 60,
            selected_slash_index: 0,
            history,
            history_index,
            history_draft: String::new(),
            pending_inputs: VecDeque::new(),
            scroll_offset: 0,
            transcript_total_lines: 0,
            transcript_view_height: 0,
            sidebar_mode: SidebarMode::Auto,
            is_busy: false,
            active_tool: None,
            animation_frame: 0,
            last_spinner_tick: now,
            last_shark_tick: now,
            started_at: now,
            exit_requested_at: None,
            total_usage: Usage::default(),
            latest_context_tokens: 0,
            latest_cache_read_tokens: 0,
            latest_cache_input_tokens: 0,
            context_window_tokens: 128_000,
            pending_approval: None,
            resume_picker: None,
            settings_picker: None,
            provider_wizard: None,
            permissions,
            fs: Arc::new(FileSystemService::new(paths)),
            hooks: Arc::new(HookEngine::default()),
            registry: Arc::new(ToolRegistry::default()),
            todos: Arc::new(Mutex::new(Vec::new())),
            scope,
            model,
            signal_tx,
            dirty: true,
            urgent_dirty: true,
            last_draw: now - Duration::from_secs(1),
        }
    }

    fn reload_runtime_config(&mut self) {
        let env_map: BTreeMap<String, String> = std::env::vars().collect();
        match load_runtime_config(&self.paths, &self.cwd, &env_map) {
            Ok(cfg) => {
                let acfg = AnthropicConfig::from_runtime_config(&cfg);
                self.model_name = cfg.model.clone();
                self.effort = cfg.reasoning_effort.clone();
                match AnthropicModelAdapter::new(acfg) {
                    Ok(adapter) => {
                        self.model = Some(Arc::new(adapter));
                        self.config_notice = None;
                    }
                    Err(e) => {
                        self.model = None;
                        self.config_notice = Some(e.to_string());
                    }
                }
                self.runtime_cfg = Some(cfg);
            }
            Err(e) => {
                self.config_notice = Some(e.to_string());
            }
        }
    }

    fn push_entry(
        &mut self,
        kind: EntryKind,
        body: impl Into<String>,
        status: EntryStatus,
        tool_name: Option<String>,
        tool_summary: Option<String>,
    ) -> usize {
        let id = self.next_entry_id;
        self.next_entry_id += 1;
        self.transcript.push(TranscriptEntry {
            id,
            kind,
            body: body.into(),
            tool_name,
            tool_summary,
            status,
        });
        self.dirty = true;
        id
    }

    fn entry_mut(&mut self, id: usize) -> Option<&mut TranscriptEntry> {
        self.transcript.iter_mut().rev().find(|e| e.id == id)
    }

    fn is_home(&self) -> bool {
        self.transcript.is_empty()
            && self.resume_picker.is_none()
            && self.settings_picker.is_none()
            && self.provider_wizard.is_none()
            && self.pending_approval.is_none()
    }

    fn sharks_animating(&self) -> bool {
        sharks_enabled()
            && self.is_home()
            && !self.is_busy
            && !self.input.trim_start().starts_with('/')
            && self.exit_requested_at.is_none()
    }

    fn remember_history(&mut self, text: &str) {
        if self.history.last().map(String::as_str) != Some(text) {
            self.history.push(text.to_string());
            save_prompt_history(&self.paths, &self.history);
        }
        self.history_index = self.history.len();
        self.history_draft.clear();
    }

    fn clear_input(&mut self) {
        self.input.clear();
        self.cursor_char = 0;
        self.composer_scroll_row = 0;
        self.selected_slash_index = 0;
    }

    fn permission_mode_label(&self) -> String {
        let mode = self.permissions.access_mode().as_str();
        let risk = if mode == "full_access" {
            " 高风险"
        } else {
            ""
        };
        let is_plan = self.permissions.mode() == PermissionMode::Plan;
        let color = if mode == "full_access" {
            YELLOW
        } else {
            SUBTLE
        };
        let label_color = if is_plan { BRIGHT_CYAN } else { ACCENT };
        let mode_tag = if is_plan { "PLAN " } else { "BUILD" };
        format!("{label_color}{BOLD}{mode_tag}{RESET} {color}{mode}{risk}{RESET}")
    }

    fn composer_border_color(&self) -> &'static str {
        if self.is_busy {
            return BRAND_LIME_DIM;
        }
        if self.permissions.mode() == PermissionMode::Plan {
            return PLAN_ACCENT;
        }
        if self.permissions.access_mode() == AccessMode::FullAccess {
            return YELLOW;
        }
        BORDER
    }

    fn busy_phase_label(&self) -> &'static str {
        if self.thinking_entry_id.is_some() {
            "Thinking…"
        } else if self.active_tool.is_some() || self.streaming_entry_id.is_some() {
            "Working…"
        } else {
            "Thinking…"
        }
    }

    fn estimated_transcript_tokens(&self) -> u64 {
        let chars: usize = self
            .transcript
            .iter()
            .map(|e| e.body.len() + e.tool_summary.as_deref().map_or(0, str::len))
            .sum();
        (chars / 4) as u64
    }

    fn render_usage_status(&self, max_w: usize) -> String {
        if max_w < 8 {
            return String::new();
        }
        if self.latest_context_tokens == 0 && !self.is_busy && self.transcript.is_empty() {
            return String::new();
        }

        let cache_pct = if self.latest_cache_input_tokens > 0 && self.latest_cache_read_tokens > 0 {
            Some(
                (self.latest_cache_read_tokens as f64 / self.latest_cache_input_tokens as f64)
                    * 100.0,
            )
        } else {
            None
        };

        let (used_tokens, is_estimate) = if self.latest_context_tokens > 0 {
            (self.latest_context_tokens, false)
        } else {
            (self.estimated_transcript_tokens(), true)
        };
        if used_tokens == 0 && cache_pct.is_none() {
            return String::new();
        }
        let ctx_pct = ((used_tokens as f64 / self.context_window_tokens as f64) * 100.0).min(100.0);

        let mut parts = Vec::new();
        if let Some(rate) = cache_pct {
            parts.push(format!("缓存命中 {rate:.1}%"));
        }
        if used_tokens > 0 {
            let prefix = if is_estimate { "约" } else { "" };
            parts.push(format!("上下文 {prefix}{ctx_pct:.1}%"));
        }
        if parts.is_empty() {
            return String::new();
        }

        let label = parts.join(" · ");
        if string_display_width(&label) > max_w {
            let mut compact = Vec::new();
            if let Some(rate) = cache_pct {
                compact.push(format!("Cache {rate:.0}%"));
            }
            if used_tokens > 0 {
                let prefix = if is_estimate { "~" } else { "" };
                compact.push(format!("Ctx {prefix}{ctx_pct:.0}%"));
            }
            return format!(
                "{SUBTLE}{}{RESET}",
                truncate_plain(&compact.join(" · "), max_w)
            );
        }

        let mut styled = format!("{SUBTLE}{label}{RESET}");
        if used_tokens > 0 && string_display_width(&label) + 8 <= max_w {
            styled.push_str(&format!("  {}", render_progress_bar(ctx_pct, 6)));
        }
        truncate_plain(&styled, max_w)
    }

    fn composer_status_lines(&self, cols: usize, show_context_meta: bool) -> Vec<String> {
        let width = cols.saturating_sub(4).max(1);
        let mode = self.permission_mode_label();
        let hint = "Tab 切换";

        if !show_context_meta {
            if self.exit_requested_at.is_some() {
                return vec![format!(
                    "  {}",
                    truncate_plain(&format!("{YELLOW}Press Ctrl+C again to exit{RESET}"), width)
                )];
            }
            let left_with_hint = if !self.is_busy {
                format!("{mode} {SUBTLE}· {hint}{RESET}")
            } else {
                mode.clone()
            };
            let right_budget = width.saturating_sub(string_display_width(&mode) + 2);
            let mut right = self.render_usage_status(right_budget);
            if right.is_empty() && !self.is_busy && self.transcript.is_empty() {
                let ml = "Shift+Enter / Alt+Enter 换行";
                if string_display_width(&left_with_hint) + 2 + string_display_width(ml) <= width {
                    right = format!("{TEXT_FAINT}{ml}{RESET}");
                }
            }
            let right_w = string_display_width(&right);
            for cand in [&left_with_hint, &mode] {
                let need =
                    string_display_width(cand) + if right.is_empty() { 0 } else { 2 + right_w };
                if need <= width {
                    if right.is_empty() {
                        return vec![format!("  {}", truncate_plain(cand, width))];
                    }
                    let gap = width - string_display_width(cand) - right_w;
                    return vec![format!(
                        "  {}",
                        truncate_plain(&format!("{cand}{}{right}", " ".repeat(gap)), width)
                    )];
                }
            }
            return vec![format!("  {}", truncate_plain(&mode, width))];
        }

        let model_display = format!("{} · {}", self.model_name, self.effort);
        let mut first = format!("{mode} {SUBTLE}· {model_display}{RESET}");
        if !self.is_busy && string_display_width(&first) + string_display_width(hint) + 3 <= width {
            first.push_str(&format!(" {SUBTLE}· {hint}{RESET}"));
        }
        let second = if self.exit_requested_at.is_some() {
            format!("{YELLOW}Press Ctrl+C again to exit{RESET}")
        } else {
            let path_styled = style_path(&self.cwd.display().to_string(), width / 2, TEXT);
            let pw = string_display_width(&path_styled);
            let usage = self.render_usage_status(width.saturating_sub(pw + 2));
            if usage.is_empty() {
                path_styled
            } else {
                let gap = width
                    .saturating_sub(pw + string_display_width(&usage))
                    .max(2);
                format!("{path_styled}{}{usage}", " ".repeat(gap))
            }
        };
        vec![
            format!("  {}", truncate_plain(&first, width)),
            format!("  {}", truncate_plain(&second, width)),
        ]
    }

    fn render_composer_block(
        &mut self,
        cols: usize,
        rows: usize,
        block_width: usize,
        busy_hints: bool,
    ) -> Vec<String> {
        let use_box = rows >= 11 && cols >= 36 && block_width >= 20;
        let prompt_width = if use_box {
            block_width.saturating_sub(4).max(4)
        } else {
            block_width
        };
        self.composer_prompt_width = prompt_width;
        let spin = spinner_char(self.animation_frame);
        let phase = self.busy_phase_label();

        if use_box {
            let max_input_lines = ((rows.saturating_sub(6)) / 3).clamp(1, 6);
            let (prompt_lines, next_scroll, cursor_row, total_rows) = render_multiline_input(
                &self.input,
                self.cursor_char,
                prompt_width,
                max_input_lines,
                self.composer_scroll_row,
                "Ask anything...",
            );
            self.composer_scroll_row = next_scroll;
            let top_title = if self.is_busy {
                format!("{BRAND_LIME}{spin}{RESET} {YELLOW}{BOLD}{phase}{RESET}")
            } else {
                String::new()
            };
            let top_right = if self.is_busy {
                format!("{SUBTLE}Ctrl+C stop{RESET}")
            } else if total_rows > prompt_lines.len() {
                format!("{SUBTLE}第 {}/{total_rows} 行{RESET}", cursor_row + 1)
            } else {
                String::new()
            };
            let mut lines = render_box(
                &prompt_lines,
                block_width,
                &top_title,
                &top_right,
                "",
                self.composer_border_color(),
            );
            if busy_hints && self.is_busy {
                lines.push(format!(
                    "{SUBTLE}Enter: queue · Alt+Enter: newline · {} queued · Ctrl+C: stop{RESET}",
                    self.pending_inputs.len()
                ));
            }
            return lines;
        }

        self.composer_scroll_row = 0;
        let mut lines = vec![
            format!("{BORDER}{}{RESET}", "─".repeat(block_width)),
            render_input_prompt(
                &self.input,
                self.cursor_char,
                prompt_width,
                "Ask anything...",
            ),
        ];
        if busy_hints && self.is_busy {
            lines.push(format!(
                "  {BRAND_LIME}{spin}{RESET} {YELLOW}{phase}{RESET}"
            ));
        }
        lines
    }

    fn render_frame(&mut self, cols: usize, rows: usize) -> Vec<String> {
        let cols = cols.max(10);
        let rows = rows.max(8);
        self.activity_header_rows.clear();

        // Full-screen modal overlays
        if let Some(wiz) = &self.provider_wizard {
            return render_provider_wizard(wiz, cols, rows);
        }
        if let Some(picker) = &self.settings_picker {
            return render_settings_picker(picker, cols, rows);
        }
        if let Some(resume) = &self.resume_picker {
            let mut frame = render_resume_picker(resume, cols, rows.saturating_sub(1));
            let folder = self.cwd.file_name().and_then(|n| n.to_str()).unwrap_or(".");
            frame.push(format!(
                "  {}  {SUBTLE}{folder}{RESET}  {SUBTLE}{} saved sessions{RESET}",
                self.permission_mode_label(),
                resume.sessions.len()
            ));
            return frame;
        }

        // Home screen (empty transcript)
        if self.transcript.is_empty() {
            return self.render_home_frame(cols, rows);
        }

        // Active conversation stream
        self.render_stream_frame(cols, rows)
    }

    fn render_home_frame(&mut self, cols: usize, rows: usize) -> Vec<String> {
        let block_width = cols.saturating_sub(4).max(4);
        let margin = "  ";
        let hero_has_meta = rows >= 16 && cols >= 54;

        let mut content = Vec::new();
        if hero_has_meta {
            for (left, right) in HOME_WORDMARK {
                content.push(format!(
                    "{BRIGHT_WHITE}{BOLD}{left}{RESET}  {BRAND_LIME}{BOLD}{right}{RESET}"
                ));
            }
            content.push(format!(
                "{SUBTLE}v{} · 本地终端编程代理{RESET}",
                env!("CARGO_PKG_VERSION")
            ));
            content.push(String::new());
            content.push(format!(
                "{TEXT_FAINT}模型{RESET}  {TEXT}{}{RESET}  {SUBTLE}· {}{RESET}",
                self.model_name, self.effort
            ));
            let dir_text = style_path(
                &self.cwd.display().to_string(),
                cols.saturating_sub(10).max(12),
                CYAN,
            );
            content.push(format!("{TEXT_FAINT}目录{RESET}  {dir_text}"));
        } else {
            content.push(format!(
                "{BRIGHT_WHITE}{BOLD}pepsi{BRAND_LIME}code{RESET}  {SUBTLE}v{}{RESET}",
                env!("CARGO_PKG_VERSION")
            ));
            if rows >= 10 {
                content.push(format!("{SUBTLE}本地终端编程代理{RESET}"));
            }
        }

        if let Some(notice) = &self.config_notice {
            content.push(String::new());
            content.push(format!("{YELLOW}{notice}{RESET}"));
        } else if rows >= 20 && !self.input.starts_with('/') {
            content.push(String::new());
            content.push(format!(
                "{BRIGHT_WHITE}{BOLD}快速开始{RESET}  {SUBTLE}输入需求，或使用常用命令{RESET}"
            ));
            content.push(format!(
                "{BRAND_LIME}·{RESET} {TEXT}/provider{RESET} {SUBTLE}配置模型{RESET}  {BRAND_LIME}·{RESET} {TEXT}/resume{RESET} {SUBTLE}继续对话{RESET}  {BRAND_LIME}·{RESET} {TEXT}/help{RESET} {SUBTLE}全部命令{RESET}"
            ));
        }

        let composer = self.render_composer_block(cols, rows, block_width, false);
        let status_lines = self.composer_status_lines(cols, !hero_has_meta);

        let visible_cmds = matching_slash_commands(&self.input);
        let menu = if !visible_cmds.is_empty() && !self.input.is_empty() {
            let entries = to_menu_entries(&visible_cmds);
            let max_r = rows
                .saturating_sub(composer.len() + status_lines.len())
                .clamp(1, 10);
            render_slash_menu(&entries, self.selected_slash_index, max_r, block_width)
        } else {
            Vec::new()
        };

        let welcome_height = rows.saturating_sub(composer.len() + menu.len() + status_lines.len());
        let mut frame: Vec<String> = content
            .into_iter()
            .take(welcome_height)
            .map(|l| format!("{margin}{l}"))
            .collect();
        while frame.len() < welcome_height {
            frame.push(String::new());
        }
        for line in menu.into_iter().chain(composer) {
            frame.push(format!("{margin}{line}"));
        }
        frame.extend(status_lines);
        while frame.len() < rows {
            frame.push(String::new());
        }
        frame.truncate(rows);

        if self.sharks_animating() && sharks_can_render(cols.saturating_sub(1), rows) {
            let protected: HashSet<usize> = (welcome_height..rows).collect();
            let elapsed = self.started_at.elapsed().as_secs_f64();
            frame = compose_ocean(&frame, cols.saturating_sub(1), rows, elapsed, &protected);
        }
        frame
    }

    fn render_stream_frame(&mut self, cols: usize, rows: usize) -> Vec<String> {
        let block_width = cols.saturating_sub(4).max(4);
        let margin = "  ";

        let input_lines = if let Some(pending) = &self.pending_approval {
            render_permission_prompt(&pending.modal, cols, rows)
        } else {
            let composer = self.render_composer_block(cols, rows, block_width, true);
            let visible_cmds = matching_slash_commands(&self.input);
            let mut combined = Vec::new();
            if !visible_cmds.is_empty() && !self.input.is_empty() {
                let entries = to_menu_entries(&visible_cmds);
                let max_r = rows.saturating_sub(composer.len() + 6).clamp(1, 10);
                for ml in render_slash_menu(&entries, self.selected_slash_index, max_r, block_width)
                {
                    combined.push(format!("{margin}{ml}"));
                }
            }
            for cl in composer {
                combined.push(format!("{margin}{cl}"));
            }
            combined
        };

        let has_top_header = rows >= 14;
        let top_header = if has_top_header {
            let width = cols.saturating_sub(1).max(8);
            let folder = self.cwd.file_name().and_then(|n| n.to_str()).unwrap_or(".");
            let left = format!(
                "  {BRIGHT_WHITE}{BOLD}pepsi{BRAND_LIME}code{RESET} {TEXT_FAINT}·{RESET} {CYAN}{folder}{RESET}"
            );
            let right_raw = format!("{SUBTLE}{} · {}{RESET} ", self.model_name, self.effort);
            let right_budget = width.saturating_sub(string_display_width(&left) + 2);
            let right = if right_budget >= 8 {
                truncate_plain(&right_raw, right_budget)
            } else {
                String::new()
            };
            let gap = width
                .saturating_sub(string_display_width(&left) + string_display_width(&right))
                .max(1);
            let row = format!("{left}{}{right}", " ".repeat(gap));
            vec![paint_row(&row, width, SURFACE_BG)]
        } else {
            Vec::new()
        };

        let status_lines = self.composer_status_lines(cols, !has_top_header);
        let header_h = top_header.len();
        let reserved = header_h + input_lines.len() + status_lines.len();
        let mut transcript_h = rows.saturating_sub(reserved);
        if transcript_h < 1 {
            let mut fallback = input_lines;
            fallback.extend(status_lines);
            let start = fallback.len().saturating_sub(rows);
            return fallback[start..].to_vec();
        }

        let todos_snapshot = self.todos.lock().expect("todos poisoned").clone();
        let has_panel_data = !todos_snapshot.is_empty();
        let want_panel = match self.sidebar_mode {
            SidebarMode::Open => true,
            SidebarMode::Closed => false,
            SidebarMode::Auto => has_panel_data,
        };
        let avail_sw = panel_width(cols, transcript_h);
        let sidebar_w = if want_panel { avail_sw } else { 0 };
        let strip = if self.sidebar_mode != SidebarMode::Closed
            && has_panel_data
            && sidebar_w == 0
            && transcript_h >= 5
        {
            let s = render_agent_strip(&todos_snapshot, cols);
            transcript_h = transcript_h.saturating_sub(s.len());
            s
        } else {
            Vec::new()
        };

        let base_content_cols = if sidebar_w > 0 {
            cols.saturating_sub(sidebar_w + 4)
        } else {
            cols
        };
        let scrollbar_col = if sidebar_w > 0 {
            base_content_cols.saturating_sub(1)
        } else {
            cols.saturating_sub(2)
        };

        let rendered = render_stream_transcript(
            &self.transcript,
            scrollbar_col.max(12),
            &self.expanded_activity_groups,
            self.streaming_entry_id,
        );
        let total = rendered.lines.len();
        self.finished_group_ids = rendered.finished_group_ids;
        self.transcript_total_lines = total;
        self.transcript_view_height = transcript_h;
        let max_offset = total.saturating_sub(transcript_h);
        self.scroll_offset = self.scroll_offset.min(max_offset);

        let end = total.saturating_sub(self.scroll_offset);
        let start = end.saturating_sub(transcript_h);
        let mut window_indices: Vec<Option<usize>> = (start..end).map(Some).collect();
        if self.scroll_offset > 0 && !window_indices.is_empty() {
            window_indices.insert(0, None);
            window_indices.truncate(transcript_h);
        }

        let pct = (self.scroll_offset * 100)
            .checked_div(max_offset)
            .unwrap_or(0);
        let scroll_marker = format!(
            "  {BORDER}──{RESET} {SUBTLE}↑ {}/{max_offset} ({pct}%){RESET} {BORDER}──{RESET}",
            self.scroll_offset
        );

        let mut transcript_lines = Vec::with_capacity(transcript_h);
        for (row_idx, maybe_idx) in window_indices.iter().enumerate() {
            match maybe_idx {
                None => transcript_lines.push(scroll_marker.clone()),
                Some(line_idx) => {
                    if let Some(&gid) = rendered.activity_headers.get(line_idx) {
                        self.activity_header_rows.insert(header_h + row_idx, gid);
                    }
                    transcript_lines.push(rendered.lines[*line_idx].clone());
                }
            }
        }
        while transcript_lines.len() < transcript_h {
            transcript_lines.push(String::new());
        }

        // Right-edge scrollbar when transcript overflows
        if total > transcript_h && scrollbar_col >= 10 {
            let thumb_h = if transcript_h > 1 {
                ((transcript_h * transcript_h) / total.max(1)).clamp(1, transcript_h - 1)
            } else {
                1
            };
            let span = transcript_h.saturating_sub(thumb_h);
            let top_ratio =
                (max_offset.saturating_sub(self.scroll_offset)) as f64 / max_offset.max(1) as f64;
            let thumb_top = (top_ratio * span as f64).round() as usize;
            for (r_idx, line) in transcript_lines.iter_mut().enumerate() {
                let track = if r_idx >= thumb_top && r_idx < thumb_top + thumb_h {
                    format!("{SUBTLE}┃{RESET}")
                } else {
                    format!("{TEXT_FAINT}│{RESET}")
                };
                *line = format!(
                    "{}{track}",
                    pad_plain(&truncate_plain(line, scrollbar_col), scrollbar_col)
                );
            }
        }

        // Optional right-hand Todo + Session sidebar
        if sidebar_w > 0 {
            let reqs = self
                .scope
                .budget
                .as_ref()
                .map(|b| b.requests_used())
                .unwrap_or(0);
            let usd = self
                .scope
                .budget
                .as_ref()
                .map(|b| b.total_cost_usd())
                .unwrap_or(0.0);
            let sidebar = render_agent_panel(
                &todos_snapshot,
                &self.model_name,
                &self.session_data.session_id,
                reqs,
                usd,
                sidebar_w,
                transcript_h,
            );
            for (left, right) in transcript_lines.iter_mut().zip(sidebar) {
                *left = format!(
                    "{} {BORDER}│{RESET} {right}",
                    pad_plain(&truncate_plain(left, base_content_cols), base_content_cols)
                );
            }
        }

        let mut frame = Vec::with_capacity(rows);
        frame.extend(top_header);
        frame.extend(transcript_lines);
        frame.extend(strip);
        frame.extend(input_lines);
        frame.extend(status_lines);
        frame
    }

    fn toggle_latest_activity_group(&mut self) {
        if let Some(&gid) = self.finished_group_ids.last() {
            if !self.expanded_activity_groups.remove(&gid) {
                self.expanded_activity_groups.insert(gid);
            }
            self.dirty = true;
        }
    }

    fn start_turn(&mut self, prompt: String) {
        let Some(model) = self.model.clone() else {
            let msg = self
                .config_notice
                .clone()
                .unwrap_or_else(|| "尚未配置模型或密钥，请先运行 /provider 配置。".into());
            self.push_entry(EntryKind::Assistant, msg, EntryStatus::Error, None, None);
            return;
        };

        self.push_entry(EntryKind::User, &prompt, EntryStatus::Normal, None, None);
        self.scroll_offset = 0;
        self.is_busy = true;
        self.active_tool = None;
        self.streaming_entry_id = None;
        self.thinking_entry_id = None;
        self.tool_entry_ids.clear();
        self.dirty = true;

        // Fresh scope per turn sharing the same budget & journal so a previous cancel doesn't stick
        let journal = self.scope.journal.clone();
        let budget = self.scope.budget.clone();
        let scope = Arc::new(ExecutionScope::new(&self.cwd, budget, journal, None));
        self.scope = Arc::clone(&scope);

        let fs = Arc::clone(&self.fs);
        let permissions = Arc::clone(&self.permissions);
        let hooks = Arc::clone(&self.hooks);
        let registry = Arc::clone(&self.registry);
        let todos = Arc::clone(&self.todos);
        let messages = Arc::clone(&self.messages);
        let paths = self.paths.clone();
        let tx = self.signal_tx.clone();

        tokio::spawn(async move {
            let mut ctx = ContextManager::new(paths);
            let mut guard = messages.lock().await;
            let tx_ev = tx.clone();
            let res = run_agent_turn_stream(
                model.as_ref(),
                &scope,
                &fs,
                &permissions,
                &hooks,
                &mut ctx,
                &registry,
                &todos,
                &mut guard,
                &prompt,
                &AgentTurnOptions::default(),
                move |ev| {
                    let _ = tx_ev.send(UiSignal::Agent(ev));
                },
            )
            .await;
            if let Err(err) = res {
                let _ = tx.send(UiSignal::TurnError(err.to_string()));
            }
            let _ = tx.send(UiSignal::TurnFinished);
        });
    }

    fn apply_signal(&mut self, sig: UiSignal) {
        self.dirty = true;
        match sig {
            UiSignal::Agent(ev) => match ev {
                AgentEvent::ThinkingStart => {
                    let id =
                        self.push_entry(EntryKind::Thinking, "", EntryStatus::Running, None, None);
                    self.thinking_entry_id = Some(id);
                }
                AgentEvent::ThinkingDelta(delta) => {
                    if let Some(id) = self.thinking_entry_id {
                        if let Some(e) = self.entry_mut(id) {
                            e.body.push_str(&delta);
                        }
                    } else {
                        let id = self.push_entry(
                            EntryKind::Thinking,
                            delta,
                            EntryStatus::Running,
                            None,
                            None,
                        );
                        self.thinking_entry_id = Some(id);
                    }
                }
                AgentEvent::ThinkingEnd => {
                    if let Some(id) = self.thinking_entry_id.take()
                        && let Some(e) = self.entry_mut(id)
                    {
                        e.status = EntryStatus::Success;
                    }
                }
                AgentEvent::MessageStart => {
                    let id =
                        self.push_entry(EntryKind::Assistant, "", EntryStatus::Running, None, None);
                    self.streaming_entry_id = Some(id);
                }
                AgentEvent::MessageDelta(delta) => {
                    if let Some(id) = self.streaming_entry_id {
                        if let Some(e) = self.entry_mut(id) {
                            e.body.push_str(&delta);
                        }
                    } else {
                        let id = self.push_entry(
                            EntryKind::Assistant,
                            delta,
                            EntryStatus::Running,
                            None,
                            None,
                        );
                        self.streaming_entry_id = Some(id);
                    }
                }
                AgentEvent::MessageEnd { content, .. } => {
                    if let Some(id) = self.streaming_entry_id.take() {
                        if let Some(e) = self.entry_mut(id) {
                            e.body = content;
                            e.status = EntryStatus::Success;
                        }
                    } else if !content.is_empty() {
                        self.push_entry(
                            EntryKind::Assistant,
                            content,
                            EntryStatus::Success,
                            None,
                            None,
                        );
                    }
                }
                AgentEvent::ToolCall {
                    call_id,
                    tool_name,
                    input,
                } => {
                    // Demote any prior streaming assistant text on a tool step into a progress note
                    if let Some(sid) = self.streaming_entry_id.take()
                        && let Some(e) = self.entry_mut(sid)
                    {
                        e.kind = EntryKind::Progress;
                        e.status = EntryStatus::Success;
                    }
                    let summary = summarize_tool_input(&tool_name, &input);
                    self.active_tool = Some(tool_name.clone());
                    let id = self.push_entry(
                        EntryKind::Tool,
                        "",
                        EntryStatus::Running,
                        Some(tool_name),
                        Some(summary),
                    );
                    self.tool_entry_ids.insert(call_id, id);
                }
                AgentEvent::ToolResult {
                    call_id,
                    tool_name,
                    content,
                    is_error,
                    ..
                } => {
                    self.active_tool = None;
                    let status = if is_error {
                        EntryStatus::Error
                    } else {
                        EntryStatus::Success
                    };
                    if let Some(eid) = self.tool_entry_ids.remove(&call_id) {
                        if let Some(e) = self.entry_mut(eid) {
                            e.body = content;
                            e.status = status;
                        }
                    } else {
                        self.push_entry(EntryKind::Tool, content, status, Some(tool_name), None);
                    }
                }
                AgentEvent::UsageUpdate(u) => {
                    // Never downgrade context/cache counters to 0 mid-turn when a gateway
                    // sends a partial or empty usage payload on message_start/message_delta.
                    let step_input = u.input_tokens + u.cache_read_tokens + u.cache_write_tokens;
                    if step_input > 0 {
                        self.latest_context_tokens = step_input;
                        self.latest_cache_input_tokens = step_input;
                        if u.cache_read_tokens > 0 || u.input_tokens > 0 {
                            self.latest_cache_read_tokens = u.cache_read_tokens;
                        }
                    } else if self.latest_context_tokens == 0 && u.total_tokens() > 0 {
                        self.latest_context_tokens = u.total_tokens();
                    }
                }
                AgentEvent::RequestRetry(r) => {
                    self.push_entry(
                        EntryKind::Progress,
                        format!("重试模型请求：{r}"),
                        EntryStatus::Normal,
                        None,
                        None,
                    );
                }
                AgentEvent::TurnEnd { usage, .. } => {
                    self.total_usage.input_tokens += usage.input_tokens;
                    self.total_usage.output_tokens += usage.output_tokens;
                    self.total_usage.cache_read_tokens += usage.cache_read_tokens;
                    self.total_usage.cache_write_tokens += usage.cache_write_tokens;
                    let step_input =
                        usage.input_tokens + usage.cache_read_tokens + usage.cache_write_tokens;
                    if step_input > 0 && self.latest_context_tokens == 0 {
                        self.latest_context_tokens = step_input;
                        self.latest_cache_input_tokens = step_input;
                        self.latest_cache_read_tokens = usage.cache_read_tokens;
                    }
                }
            },
            UiSignal::TurnError(err) => {
                self.urgent_dirty = true;
                self.streaming_entry_id = None;
                self.thinking_entry_id = None;
                self.active_tool = None;
                self.push_entry(EntryKind::Assistant, err, EntryStatus::Error, None, None);
            }
            UiSignal::TurnFinished => {
                self.urgent_dirty = true;
                self.is_busy = false;
                self.active_tool = None;
                self.streaming_entry_id = None;
                self.thinking_entry_id = None;
                self.persist_session();
                if let Some(next_prompt) = self.pending_inputs.pop_front() {
                    self.start_turn(next_prompt);
                }
            }
            UiSignal::ApprovalPrompt(req, responder) => {
                self.urgent_dirty = true;
                self.pending_approval = Some(PendingApproval {
                    modal: PermissionModalState::new(req),
                    responder,
                });
            }
        }
    }

    fn persist_session(&mut self) {
        if let Ok(guard) = self.messages.try_lock() {
            self.session_data.messages = guard
                .iter()
                .filter_map(|m| serde_json::to_value(m).ok())
                .collect();
        }
        self.session_data.access_mode = self.permissions.access_mode().as_str().into();
        self.session_data.permission_mode = self.permissions.mode().as_str().into();
        self.session_data.plan_file_path = self
            .permissions
            .plan_file_path()
            .map(|p| p.display().to_string());
        let store = SessionStore::new(self.paths.clone());
        let _ = store.save_session(&mut self.session_data);
    }

    fn rebuild_transcript_from_session(&mut self, loaded: SessionData) {
        self.transcript.clear();
        self.latest_context_tokens = 0;
        self.latest_cache_read_tokens = 0;
        self.latest_cache_input_tokens = 0;
        self.expanded_activity_groups.clear();
        self.scroll_offset = 0;
        let parsed: Vec<ChatMessage> = loaded
            .messages
            .iter()
            .filter_map(|v| serde_json::from_value(v.clone()).ok())
            .collect();

        for msg in &parsed {
            if msg.internal.unwrap_or(false) {
                continue;
            }
            match msg.role {
                Some(ChatRole::User) => {
                    let body = msg
                        .display_content
                        .as_deref()
                        .or(msg.content.as_deref())
                        .unwrap_or("");
                    self.push_entry(EntryKind::User, body, EntryStatus::Normal, None, None);
                }
                Some(ChatRole::Assistant) => {
                    let body = msg.content.as_deref().unwrap_or("");
                    let st = if msg.is_error.unwrap_or(false) {
                        EntryStatus::Error
                    } else {
                        EntryStatus::Success
                    };
                    self.push_entry(EntryKind::Assistant, body, st, None, None);
                }
                Some(ChatRole::AssistantProgress) => {
                    let body = msg.content.as_deref().unwrap_or("");
                    self.push_entry(EntryKind::Progress, body, EntryStatus::Success, None, None);
                }
                Some(ChatRole::AssistantThinking) => {
                    if let Some(blocks) = &msg.blocks {
                        let text: String = blocks
                            .iter()
                            .filter_map(|b| match b {
                                pepsicode_protocol::ProviderThinkingBlock::Thinking {
                                    thinking,
                                    ..
                                } => Some(thinking.as_str()),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        if !text.trim().is_empty() {
                            self.push_entry(
                                EntryKind::Thinking,
                                text,
                                EntryStatus::Success,
                                None,
                                None,
                            );
                        }
                    }
                }
                Some(ChatRole::ToolResult) => {
                    let name = msg.tool_name.clone().unwrap_or_else(|| "tool".into());
                    let body = msg.content.as_deref().unwrap_or("");
                    let st = if msg.is_error.unwrap_or(false) {
                        EntryStatus::Error
                    } else {
                        EntryStatus::Success
                    };
                    self.push_entry(EntryKind::Tool, body, st, Some(name), None);
                }
                _ => {}
            }
        }

        if let Ok(am) = AccessMode::parse(&loaded.access_mode) {
            self.permissions.set_access_mode(am);
        }
        self.session_data = loaded;
        self.messages = Arc::new(tokio::sync::Mutex::new(parsed));
        self.dirty = true;
    }

    async fn execute_slash_command(&mut self, raw: &str) -> bool {
        let trimmed = raw.trim();
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let cmd = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("").trim();

        match cmd {
            "/exit" | "/quit" => return true,
            "/help" => {
                self.push_entry(
                    EntryKind::Assistant,
                    format_help_markdown(),
                    EntryStatus::Success,
                    None,
                    None,
                );
            }
            "/clear" => {
                self.transcript.clear();
                self.expanded_activity_groups.clear();
                self.scroll_offset = 0;
                self.session_data = SessionData::new(self.cwd.display().to_string());
                self.messages = Arc::new(tokio::sync::Mutex::new(Vec::new()));
                self.total_usage = Usage::default();
                self.latest_context_tokens = 0;
                self.latest_cache_read_tokens = 0;
                self.latest_cache_input_tokens = 0;
            }
            "/history" => {
                let body = if self.history.is_empty() {
                    "暂无输入历史。".to_string()
                } else {
                    self.history
                        .iter()
                        .rev()
                        .take(20)
                        .enumerate()
                        .map(|(i, h)| format!("{}. `{h}`", i + 1))
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                self.push_entry(EntryKind::Assistant, body, EntryStatus::Success, None, None);
            }
            "/plan" => {
                let plan_file = self
                    .paths
                    .pepsi_code_dir
                    .join("plans")
                    .join(format!("{}.md", self.session_data.session_id));
                self.permissions.enter_plan_mode(plan_file.clone());
                self.push_entry(
                    EntryKind::Assistant,
                    format!("已进入 **Plan 只读规划模式**（计划文件：`{}`）。按 `Tab` 或 `/build` 切回 Build 模式。", plan_file.display()),
                    EntryStatus::Success,
                    None,
                    None,
                );
                if !rest.is_empty() {
                    self.start_turn(rest.to_string());
                }
            }
            "/build" => {
                self.permissions.exit_plan_mode();
                self.push_entry(
                    EntryKind::Assistant,
                    "已切回 **Build 构建模式**。",
                    EntryStatus::Success,
                    None,
                    None,
                );
            }
            "/panel" => {
                self.sidebar_mode = match rest {
                    "on" | "open" => SidebarMode::Open,
                    "off" | "closed" => SidebarMode::Closed,
                    "auto" => SidebarMode::Auto,
                    _ => match self.sidebar_mode {
                        SidebarMode::Open => SidebarMode::Closed,
                        _ => SidebarMode::Open,
                    },
                };
                self.dirty = true;
            }
            "/resume" => {
                let store = SessionStore::new(self.paths.clone());
                let sessions = store.list_sessions();
                self.resume_picker = Some(ResumePickerState {
                    sessions,
                    selected: 0,
                });
            }
            "/permissions" => {
                let current = self.permissions.access_mode().as_str().to_string();
                let options = vec![
                    SettingOption {
                        value: "ask".into(),
                        label: "每次询问".into(),
                        description: "编辑文件、执行本地命令、项目外访问和外部工具均需确认".into(),
                    },
                    SettingOption {
                        value: "auto".into(),
                        label: "自动审批".into(),
                        description: "项目内编辑与常规命令自动放行；高风险命令和外部工具需确认"
                            .into(),
                    },
                    SettingOption {
                        value: "full_access".into(),
                        label: "完全信任（高风险）".into(),
                        description: "文件、命令及外部工具均免权限确认（deny 规则仍生效）".into(),
                    },
                    SettingOption {
                        value: "read_only".into(),
                        label: "只读模式".into(),
                        description: "禁止一切文件修改与命令执行".into(),
                    },
                ];
                let selected = options.iter().position(|o| o.value == current).unwrap_or(1);
                self.settings_picker = Some(SettingsPickerState {
                    kind: SettingsPickerKind::Permissions,
                    provider_name: String::new(),
                    model_name: self.model_name.clone(),
                    options,
                    current,
                    selected,
                    persist: false,
                    notice: String::new(),
                    error: String::new(),
                });
            }
            "/provider" => {
                if rest == "add" {
                    self.provider_wizard = Some(ProviderWizardState::new("custom", "", ""));
                } else {
                    self.open_provider_picker();
                }
            }
            "/model" => {
                if !rest.is_empty() && rest != "list" && rest != "refresh" {
                    self.apply_model_override(rest, false);
                } else {
                    self.open_model_picker();
                }
            }
            "/effort" => {
                let levels = [
                    ("default", "默认", "由服务端决定思考方式与强度"),
                    ("off", "关闭思考", "不启用额外思考"),
                    ("low", "低", "速度优先，适合简单任务"),
                    ("medium", "中", "兼顾响应速度与推理深度"),
                    ("high", "高", "适合复杂分析与编程任务"),
                    ("max", "最高", "使用最高支持强度，可能增加耗时和费用"),
                ];
                let options: Vec<SettingOption> = levels
                    .iter()
                    .map(|(v, l, d)| SettingOption {
                        value: (*v).into(),
                        label: (*l).into(),
                        description: (*d).into(),
                    })
                    .collect();
                let selected = options
                    .iter()
                    .position(|o| o.value == self.effort)
                    .unwrap_or(0);
                self.settings_picker = Some(SettingsPickerState {
                    kind: SettingsPickerKind::Effort,
                    provider_name: self
                        .runtime_cfg
                        .as_ref()
                        .and_then(|c| c.provider_name.clone())
                        .unwrap_or_default(),
                    model_name: self.model_name.clone(),
                    options,
                    current: self.effort.clone(),
                    selected,
                    persist: false,
                    notice: String::new(),
                    error: String::new(),
                });
            }
            "/status" => {
                let reqs = self
                    .scope
                    .budget
                    .as_ref()
                    .map(|b| b.requests_used())
                    .unwrap_or(0);
                let usd = self
                    .scope
                    .budget
                    .as_ref()
                    .map(|b| b.total_cost_usd())
                    .unwrap_or(0.0);
                let provider_str = self
                    .runtime_cfg
                    .as_ref()
                    .and_then(|c| c.provider_name.as_deref())
                    .unwrap_or("default");
                let msg = format!(
                    "### PepsiCode 状态摘要\n- **内核**: Rust Native v{}\n- **服务商**: `{provider_str}`\n- **模型**: `{}` · `{}`\n- **模式**: `{}` / `{}`\n- **工作区**: `{}`\n- **会话 ID**: `{}`\n- **已用请求**: {} 次 · 估算费用 `${usd:.4}`",
                    env!("CARGO_PKG_VERSION"),
                    self.model_name,
                    self.effort,
                    self.permissions.mode().as_str(),
                    self.permissions.access_mode().as_str(),
                    self.cwd.display(),
                    self.session_data.session_id,
                    reqs
                );
                self.push_entry(EntryKind::Assistant, msg, EntryStatus::Success, None, None);
            }
            "/cost" => {
                let reqs = self
                    .scope
                    .budget
                    .as_ref()
                    .map(|b| b.requests_used())
                    .unwrap_or(0);
                let usd = self
                    .scope
                    .budget
                    .as_ref()
                    .map(|b| b.total_cost_usd())
                    .unwrap_or(0.0);
                let msg = format!(
                    "**Token 与费用统计**\n- 请求次数: `{reqs}`\n- 输入 Token: `{}`\n- 输出 Token: `{}`\n- 缓存命中读取: `{}`\n- 估算费用: `${usd:.4}`",
                    self.total_usage.input_tokens,
                    self.total_usage.output_tokens,
                    self.total_usage.cache_read_tokens
                );
                self.push_entry(EntryKind::Assistant, msg, EntryStatus::Success, None, None);
            }
            "/context" => {
                let chars = self
                    .messages
                    .try_lock()
                    .map(|m| ContextManager::estimate_chars(&m))
                    .unwrap_or(0);
                let msg = format!(
                    "**上下文统计**\n- 当前消息估算字符: `{chars}`\n- 估算 Token: `~{}`\n- 上下文窗口参考: `{}`",
                    chars / 4,
                    self.context_window_tokens
                );
                self.push_entry(EntryKind::Assistant, msg, EntryStatus::Success, None, None);
            }
            "/tasks" => {
                let todos = self.todos.lock().expect("todos poisoned").clone();
                let body = if todos.is_empty() {
                    "当前没有 Todo 任务。".to_string()
                } else {
                    todos
                        .iter()
                        .map(|t| {
                            let st = t.get("status").and_then(Value::as_str).unwrap_or("pending");
                            let content = t.get("content").and_then(Value::as_str).unwrap_or("");
                            format!("- `[{st}]` {content}")
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                self.push_entry(EntryKind::Assistant, body, EntryStatus::Success, None, None);
            }
            "/tools" => {
                let names = self.registry.list_names();
                let body = format!(
                    "### 已注册内置工具（{} 个）\n{}",
                    names.len(),
                    names
                        .into_iter()
                        .map(|n| format!("- `{n}`"))
                        .collect::<Vec<_>>()
                        .join("\n")
                );
                self.push_entry(EntryKind::Assistant, body, EntryStatus::Success, None, None);
            }
            "/hooks" => {
                let rules = self.hooks.rules();
                let body = if rules.is_empty() {
                    "当前未配置 Hooks v2 规则。".to_string()
                } else {
                    rules
                        .iter()
                        .map(|r| format!("- `{}` ({:?})", r.name, r.event))
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                self.push_entry(EntryKind::Assistant, body, EntryStatus::Success, None, None);
            }
            "/mcp" => {
                let body = match &self.runtime_cfg {
                    Some(cfg) if !cfg.mcp_servers.is_empty() => {
                        let mut lines = vec![format!(
                            "### 已配置的 MCP 服务器（{} 个）",
                            cfg.mcp_servers.len()
                        )];
                        for (name, val) in &cfg.mcp_servers {
                            let target = val
                                .get("command")
                                .or_else(|| val.get("url"))
                                .and_then(Value::as_str)
                                .unwrap_or("(未指定)");
                            lines.push(format!("- `{name}` → `{target}`"));
                        }
                        lines.join("\n")
                    }
                    _ => {
                        "当前未配置 MCP 服务器（`~/.pepsi-code/mcp.json` 或 `.mcp.json`）。".into()
                    }
                };
                self.push_entry(EntryKind::Assistant, body, EntryStatus::Success, None, None);
            }
            "/config" => {
                let env_map: BTreeMap<String, String> = std::env::vars().collect();
                let diag = format_config_diagnostic(&self.paths, &self.cwd, &env_map);
                self.push_entry(
                    EntryKind::Assistant,
                    format!("```text\n{diag}\n```"),
                    EntryStatus::Success,
                    None,
                    None,
                );
            }
            "/config-paths" => {
                let body = format!(
                    "- 设置文件: `{}`\n- 会话目录: `{}`\n- 执行日志: `{}`\n- 全局 MCP: `{}`",
                    self.paths.settings_path().display(),
                    self.paths.sessions_dir().display(),
                    self.paths.executions_dir().display(),
                    self.paths.mcp_path().display()
                );
                self.push_entry(EntryKind::Assistant, body, EntryStatus::Success, None, None);
            }
            "/transcript-save" => {
                if rest.is_empty() {
                    self.push_entry(
                        EntryKind::Assistant,
                        "用法：`/transcript-save <path>`",
                        EntryStatus::Error,
                        None,
                        None,
                    );
                } else {
                    let target = self.cwd.join(rest);
                    let dump: String = self
                        .transcript
                        .iter()
                        .map(|e| format!("[{:?}]\n{}\n", e.kind, e.body))
                        .collect::<Vec<_>>()
                        .join("\n---\n");
                    match std::fs::write(&target, dump) {
                        Ok(()) => {
                            self.push_entry(
                                EntryKind::Assistant,
                                format!("已导出对话记录至 `{}`", target.display()),
                                EntryStatus::Success,
                                None,
                                None,
                            );
                        }
                        Err(e) => {
                            self.push_entry(
                                EntryKind::Assistant,
                                format!("导出失败：{e}"),
                                EntryStatus::Error,
                                None,
                                None,
                            );
                        }
                    };
                }
            }
            "/ls" => {
                let input = if rest.is_empty() {
                    json!({})
                } else {
                    json!({"path": rest})
                };
                self.run_local_tool("list_files", input).await;
            }
            "/read" => {
                if rest.is_empty() {
                    self.push_entry(
                        EntryKind::Assistant,
                        "用法：`/read <path>`",
                        EntryStatus::Error,
                        None,
                        None,
                    );
                } else {
                    self.run_local_tool("read_file", json!({"path": rest}))
                        .await;
                }
            }
            "/grep" => {
                if rest.is_empty() {
                    self.push_entry(
                        EntryKind::Assistant,
                        "用法：`/grep <pattern> [path]`",
                        EntryStatus::Error,
                        None,
                        None,
                    );
                } else {
                    let mut p = rest.splitn(2, char::is_whitespace);
                    let pat = p.next().unwrap_or("");
                    let path = p.next().map(str::trim).filter(|s| !s.is_empty());
                    let input = match path {
                        Some(dir) => json!({"pattern": pat, "path": dir}),
                        None => json!({"pattern": pat}),
                    };
                    self.run_local_tool("grep_files", input).await;
                }
            }
            "/cmd" => {
                if rest.is_empty() {
                    self.push_entry(
                        EntryKind::Assistant,
                        "用法：`/cmd <command>`",
                        EntryStatus::Error,
                        None,
                        None,
                    );
                } else {
                    self.run_local_tool("run_command", json!({"command": rest}))
                        .await;
                }
            }
            "/worktree" => {
                self.run_local_tool("worktree", json!({"action": "list"}))
                    .await;
            }
            "/queue" => {
                if !rest.is_empty() {
                    self.pending_inputs.push_back(rest.to_string());
                }
            }
            _ => {
                self.push_entry(
                    EntryKind::Assistant,
                    format!("未知命令 `{cmd}`，输入 `/help` 查看所有命令。"),
                    EntryStatus::Error,
                    None,
                    None,
                );
            }
        }
        false
    }

    async fn run_local_tool(&mut self, tool_name: &str, input: Value) {
        let Some(tool) = self.registry.get(tool_name) else {
            return;
        };
        let summary = summarize_tool_input(tool_name, &input);
        let eid = self.push_entry(
            EntryKind::Tool,
            "",
            EntryStatus::Running,
            Some(tool_name.to_string()),
            Some(summary),
        );
        let tctx = ToolContext {
            cwd: &self.cwd,
            scope: &self.scope,
            fs: &self.fs,
            permissions: &self.permissions,
            todos: &self.todos,
        };
        let out = tool.execute(&tctx, input).await;
        if let Some(e) = self.entry_mut(eid) {
            e.body = out.content;
            e.status = if out.is_error {
                EntryStatus::Error
            } else {
                EntryStatus::Success
            };
        }
        self.scroll_offset = 0;
        self.dirty = true;
    }

    fn open_provider_picker(&mut self) {
        let presets = [
            ("deepseek", "DeepSeek"),
            ("kimi", "Kimi"),
            ("glm", "GLM（智谱）"),
            ("qwen", "千问（百炼）"),
            ("custom", "自定义厂商"),
        ];
        let mut options = Vec::new();
        let configured_map = self.runtime_cfg.as_ref().map(|c| &c.providers);
        let current = self
            .runtime_cfg
            .as_ref()
            .and_then(|c| c.provider.clone())
            .unwrap_or_default();

        for (id, default_name) in presets {
            let prof = configured_map.and_then(|m| m.get(id));
            if id == "custom" && prof.is_none() {
                continue;
            }
            let label = prof
                .map(|p| p.provider_name.clone())
                .unwrap_or_else(|| default_name.to_string());
            let configured = prof.is_some_and(|p| p.api_key.is_some() || p.auth_token.is_some());
            let desc = if configured {
                format!(
                    "独立 API Key 已配置 · 模型：{}",
                    prof.map(|p| p.model.as_str()).unwrap_or("")
                )
            } else {
                "未配置，选择后填写 API Key".to_string()
            };
            options.push(SettingOption {
                value: id.into(),
                label,
                description: desc,
            });
        }
        options.push(SettingOption {
            value: "__add__".into(),
            label: "+ 自定义厂商".into(),
            description: "逐步配置其他 Anthropic 兼容服务商".into(),
        });
        let selected = options.iter().position(|o| o.value == current).unwrap_or(0);
        self.settings_picker = Some(SettingsPickerState {
            kind: SettingsPickerKind::Provider,
            provider_name: self
                .runtime_cfg
                .as_ref()
                .and_then(|c| c.provider_name.clone())
                .unwrap_or_default(),
            model_name: self.model_name.clone(),
            options,
            current,
            selected,
            persist: true,
            notice: String::new(),
            error: String::new(),
        });
    }

    fn open_model_picker(&mut self) {
        let mut options = Vec::new();
        let mut seen = HashSet::new();
        if !self.model_name.is_empty() && self.model_name != "unconfigured" {
            seen.insert(self.model_name.clone());
            options.push(SettingOption {
                value: self.model_name.clone(),
                label: self.model_name.clone(),
                description: "当前正在使用的模型".into(),
            });
        }
        if let Some(cfg) = &self.runtime_cfg {
            for prof in cfg.providers.values() {
                if !prof.model.is_empty() && seen.insert(prof.model.clone()) {
                    options.push(SettingOption {
                        value: prof.model.clone(),
                        label: prof.model.clone(),
                        description: format!("来自服务商 {}", prof.provider_name),
                    });
                }
            }
        }
        let selected = options
            .iter()
            .position(|o| o.value == self.model_name)
            .unwrap_or(0);
        self.settings_picker = Some(SettingsPickerState {
            kind: SettingsPickerKind::Model,
            provider_name: self
                .runtime_cfg
                .as_ref()
                .and_then(|c| c.provider_name.clone())
                .unwrap_or_default(),
            model_name: self.model_name.clone(),
            options,
            current: self.model_name.clone(),
            selected,
            persist: false,
            notice: "也可直接运行 `/model <模型ID>` 切换到任意模型 ID。".into(),
            error: String::new(),
        });
    }

    fn apply_model_override(&mut self, model_id: &str, persist: bool) {
        self.model_name = model_id.to_string();
        if let Some(cfg) = self.runtime_cfg.as_mut() {
            cfg.model = model_id.to_string();
            let acfg = AnthropicConfig::from_runtime_config(cfg);
            if let Ok(adapter) = AnthropicModelAdapter::new(acfg) {
                self.model = Some(Arc::new(adapter));
                self.config_notice = None;
            }
        }
        if persist {
            let mut updates = Map::new();
            updates.insert("model".into(), json!(model_id));
            let _ = save_settings_updates(&self.paths, &updates);
        }
        self.push_entry(
            EntryKind::Assistant,
            format!("已切换模型：`{model_id}` √"),
            EntryStatus::Success,
            None,
            None,
        );
    }

    fn apply_provider_selection(&mut self, provider_id: &str, persist: bool) {
        if provider_id == "__add__" {
            self.provider_wizard = Some(ProviderWizardState::new("custom", "", ""));
            return;
        }
        let configured = self
            .runtime_cfg
            .as_ref()
            .and_then(|c| c.providers.get(provider_id))
            .is_some_and(|p| p.api_key.is_some() || p.auth_token.is_some());
        if !configured {
            let (name, url) = match provider_id {
                "deepseek" => ("DeepSeek", "https://api.deepseek.com/anthropic"),
                "kimi" => ("Kimi", "https://api.moonshot.cn/anthropic"),
                "glm" => ("GLM（智谱）", "https://open.bigmodel.cn/api/anthropic"),
                "qwen" => (
                    "千问（百炼）",
                    "https://dashscope.aliyuncs.com/apps/anthropic",
                ),
                _ => ("", ""),
            };
            self.provider_wizard = Some(ProviderWizardState::new(provider_id, name, url));
            return;
        }
        if let Some(prof) = self
            .runtime_cfg
            .as_ref()
            .and_then(|c| c.providers.get(provider_id))
            .cloned()
        {
            if let Some(cfg) = self.runtime_cfg.as_mut() {
                cfg.provider = Some(prof.provider.clone());
                cfg.provider_name = Some(prof.provider_name.clone());
                cfg.auth_type = prof.auth_type;
                cfg.base_url = prof.base_url.clone();
                cfg.api_key = prof.api_key.clone();
                cfg.auth_token = prof.auth_token.clone();
                cfg.model = prof.model.clone();
                cfg.reasoning_effort = prof.reasoning_effort.clone();
                let acfg = AnthropicConfig::from_runtime_config(cfg);
                if let Ok(adapter) = AnthropicModelAdapter::new(acfg) {
                    self.model = Some(Arc::new(adapter));
                    self.config_notice = None;
                }
            }
            self.model_name = prof.model.clone();
            self.effort = prof.reasoning_effort.clone();
            if persist {
                let mut updates = Map::new();
                updates.insert("provider".into(), json!(prof.provider));
                updates.insert("model".into(), json!(prof.model));
                let _ = save_settings_updates(&self.paths, &updates);
            }
            self.push_entry(
                EntryKind::Assistant,
                format!(
                    "已切换服务商：**{}**（模型 `{}`）√",
                    prof.provider_name, prof.model
                ),
                EntryStatus::Success,
                None,
                None,
            );
        }
    }
}

/// Launch the full-screen PepsiCode Rust TUI.
pub async fn run_tui(cwd: PathBuf) -> Result<(), TuiError> {
    let _guard = TerminalGuard::enter()?;
    let mut renderer = FrameRenderer::new();
    let (signal_tx, mut signal_rx) = mpsc::unbounded_channel();
    let mut app = AppState::new(cwd, ConfigPaths::default_paths(), signal_tx);

    loop {
        while let Ok(sig) = signal_rx.try_recv() {
            app.apply_signal(sig);
        }

        let now = Instant::now();
        // Reset double-Ctrl+C exit warning after 2 seconds
        if let Some(at) = app.exit_requested_at
            && now.duration_since(at) >= Duration::from_secs(2)
        {
            app.exit_requested_at = None;
            app.dirty = true;
        }
        // Advance busy spinner at 10 FPS
        if app.is_busy
            && app.pending_approval.is_none()
            && now.duration_since(app.last_spinner_tick) >= Duration::from_millis(100)
        {
            app.last_spinner_tick = now;
            app.animation_frame = app.animation_frame.wrapping_add(1);
            app.dirty = true;
        }
        // Advance home shark background at 10 FPS
        if app.sharks_animating()
            && now.duration_since(app.last_shark_tick)
                >= Duration::from_secs_f64(FRAME_INTERVAL_SECS)
        {
            app.last_shark_tick = now;
            app.dirty = true;
        }

        let should_draw = app.urgent_dirty
            || (app.dirty && now.duration_since(app.last_draw) >= Duration::from_millis(33));
        if should_draw {
            let (cols, rows) = terminal::size().unwrap_or((100, 30));
            let frame = app.render_frame(cols as usize, rows as usize);
            renderer.draw(&frame, cols as usize, rows as usize)?;
            app.dirty = false;
            app.urgent_dirty = false;
            app.last_draw = now;
        }

        let poll_ms = if app.dirty {
            // Dirty frame waiting for the 33ms (~30 FPS) paint window
            33u64.saturating_sub(now.duration_since(app.last_draw).as_millis() as u64)
        } else if app.is_busy || app.sharks_animating() {
            33
        } else {
            80
        };
        if event::poll(Duration::from_millis(poll_ms.max(1)))? {
            let mut should_exit = false;
            loop {
                match event::read()? {
                    CEvent::Key(key) if key.kind != KeyEventKind::Release => {
                        app.dirty = true;
                        app.urgent_dirty = true;
                        if handle_key(&mut app, key).await {
                            should_exit = true;
                            break;
                        }
                    }
                    CEvent::Paste(text) => {
                        app.dirty = true;
                        app.urgent_dirty = true;
                        handle_paste(&mut app, &text);
                    }
                    CEvent::Mouse(mouse) => {
                        let before = app.dirty;
                        handle_mouse(&mut app, mouse);
                        if app.dirty && !before {
                            app.urgent_dirty = true;
                        }
                    }
                    CEvent::Resize(_, _) => {
                        renderer.invalidate();
                        app.dirty = true;
                        app.urgent_dirty = true;
                    }
                    _ => {}
                }
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
            if should_exit {
                break;
            }
        }
    }

    Ok(())
}

fn handle_paste(app: &mut AppState, text: &str) {
    let cleaned = text.replace("\r\n", "\n").replace('\r', "\n");
    if let Some(wiz) = app.provider_wizard.as_mut() {
        let single = cleaned.replace('\n', "");
        let byte_idx = char_to_byte(&wiz.text, wiz.cursor);
        wiz.text.insert_str(byte_idx, &single);
        wiz.cursor += single.chars().count();
        return;
    }
    let byte_idx = char_to_byte(&app.input, app.cursor_char);
    app.input.insert_str(byte_idx, &cleaned);
    app.cursor_char += cleaned.chars().count();
}

fn handle_mouse(app: &mut AppState, mouse: MouseEvent) {
    match mouse.kind {
        MouseEventKind::ScrollUp => {
            if let Some(pending) = app.pending_approval.as_mut() {
                pending.modal.details_scroll = pending.modal.details_scroll.saturating_sub(3);
                app.dirty = true;
            } else if !app.transcript.is_empty() {
                let max_off = app
                    .transcript_total_lines
                    .saturating_sub(app.transcript_view_height);
                app.scroll_offset = (app.scroll_offset + 3).min(max_off);
                app.dirty = true;
            }
        }
        MouseEventKind::ScrollDown => {
            if let Some(pending) = app.pending_approval.as_mut() {
                pending.modal.details_scroll = pending.modal.details_scroll.saturating_add(3);
                app.dirty = true;
            } else if !app.transcript.is_empty() {
                app.scroll_offset = app.scroll_offset.saturating_sub(3);
                app.dirty = true;
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            let row = mouse.row as usize;
            if let Some(&gid) = app.activity_header_rows.get(&row) {
                if !app.expanded_activity_groups.remove(&gid) {
                    app.expanded_activity_groups.insert(gid);
                }
                app.dirty = true;
            }
        }
        _ => {}
    }
}

async fn handle_key(app: &mut AppState, key: KeyEvent) -> bool {
    // 1. Provider Setup Wizard
    if app.provider_wizard.is_some() {
        handle_wizard_key(app, key);
        return false;
    }

    // 2. Settings Picker
    if app.settings_picker.is_some() {
        handle_settings_picker_key(app, key);
        return false;
    }

    // 3. Resume Picker
    if app.resume_picker.is_some() {
        handle_resume_picker_key(app, key);
        return false;
    }

    // 4. Inline Permission Approval Prompt
    if app.pending_approval.is_some() {
        handle_permission_key(app, key);
        return false;
    }

    // Global Ctrl shortcuts
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('c') => {
                if app.is_busy {
                    app.scope.cancellation.cancel();
                    app.pending_inputs.clear();
                    return false;
                }
                if !app.input.is_empty() {
                    app.clear_input();
                    return false;
                }
                if let Some(at) = app.exit_requested_at
                    && at.elapsed() < Duration::from_secs(2)
                {
                    return true;
                }
                app.exit_requested_at = Some(Instant::now());
                return false;
            }
            KeyCode::Char('b') => {
                app.sidebar_mode = match app.sidebar_mode {
                    SidebarMode::Open => SidebarMode::Closed,
                    _ => SidebarMode::Open,
                };
                return false;
            }
            KeyCode::Char('o') => {
                app.toggle_latest_activity_group();
                return false;
            }
            KeyCode::Char('a') => {
                app.cursor_char = 0;
                return false;
            }
            KeyCode::Char('e') => {
                app.cursor_char = app.input.chars().count();
                return false;
            }
            KeyCode::Char('u') => {
                let b = char_to_byte(&app.input, app.cursor_char);
                app.input.drain(..b);
                app.cursor_char = 0;
                return false;
            }
            KeyCode::Char('w') => {
                delete_prev_word(&mut app.input, &mut app.cursor_char);
                return false;
            }
            _ => {}
        }
    }

    app.exit_requested_at = None;
    let visible_cmds = matching_slash_commands(&app.input);
    let menu_open = !visible_cmds.is_empty() && !app.input.is_empty();

    match key.code {
        KeyCode::Esc => {
            if menu_open {
                app.clear_input();
            } else if app.is_busy {
                app.scope.cancellation.cancel();
            }
        }
        KeyCode::Tab => {
            if menu_open {
                let idx = app.selected_slash_index.min(visible_cmds.len() - 1);
                let completion = visible_cmds[idx].usage.to_string();
                app.input = completion;
                app.cursor_char = app.input.chars().count();
                app.selected_slash_index = 0;
            } else if app.input.trim().is_empty() {
                // Toggle PLAN / BUILD just like original PepsiCode!
                if app.permissions.mode() == PermissionMode::Plan {
                    app.permissions.exit_plan_mode();
                } else {
                    let plan_file = app
                        .paths
                        .pepsi_code_dir
                        .join("plans")
                        .join(format!("{}.md", app.session_data.session_id));
                    app.permissions.enter_plan_mode(plan_file);
                }
            }
        }
        KeyCode::Up => {
            if menu_open {
                app.selected_slash_index = app
                    .selected_slash_index
                    .checked_sub(1)
                    .unwrap_or(visible_cmds.len() - 1);
            } else if let Some(prev) =
                move_cursor_vertical(&app.input, app.cursor_char, app.composer_prompt_width, -1)
            {
                app.cursor_char = prev;
            } else if !app.history.is_empty() && app.history_index > 0 {
                if app.history_index == app.history.len() {
                    app.history_draft = app.input.clone();
                }
                app.history_index -= 1;
                app.input = app.history[app.history_index].clone();
                app.cursor_char = app.input.chars().count();
            }
        }
        KeyCode::Down => {
            if menu_open {
                app.selected_slash_index = (app.selected_slash_index + 1) % visible_cmds.len();
            } else if let Some(next) =
                move_cursor_vertical(&app.input, app.cursor_char, app.composer_prompt_width, 1)
            {
                app.cursor_char = next;
            } else if app.history_index < app.history.len() {
                app.history_index += 1;
                app.input = if app.history_index == app.history.len() {
                    app.history_draft.clone()
                } else {
                    app.history[app.history_index].clone()
                };
                app.cursor_char = app.input.chars().count();
            }
        }
        KeyCode::Left => {
            app.cursor_char = app.cursor_char.saturating_sub(1);
        }
        KeyCode::Right => {
            let len = app.input.chars().count();
            app.cursor_char = (app.cursor_char + 1).min(len);
        }
        KeyCode::Home => {
            app.cursor_char = 0;
        }
        KeyCode::End => {
            app.cursor_char = app.input.chars().count();
        }
        KeyCode::PageUp => {
            let max_off = app
                .transcript_total_lines
                .saturating_sub(app.transcript_view_height);
            app.scroll_offset = (app.scroll_offset + 8).min(max_off);
        }
        KeyCode::PageDown => {
            app.scroll_offset = app.scroll_offset.saturating_sub(8);
        }
        KeyCode::Backspace => {
            if app.cursor_char > 0 {
                let start = char_to_byte(&app.input, app.cursor_char - 1);
                let end = char_to_byte(&app.input, app.cursor_char);
                app.input.drain(start..end);
                app.cursor_char -= 1;
                app.selected_slash_index = 0;
            }
        }
        KeyCode::Delete => {
            let len = app.input.chars().count();
            if app.cursor_char < len {
                let start = char_to_byte(&app.input, app.cursor_char);
                let end = char_to_byte(&app.input, app.cursor_char + 1);
                app.input.drain(start..end);
                app.selected_slash_index = 0;
            }
        }
        KeyCode::Enter => {
            if key.modifiers.contains(KeyModifiers::SHIFT)
                || key.modifiers.contains(KeyModifiers::ALT)
            {
                let b = char_to_byte(&app.input, app.cursor_char);
                app.input.insert(b, '\n');
                app.cursor_char += 1;
                return false;
            }
            // If slash menu is open and user typed partial prefix, accept highlighted command
            let submitted = if menu_open && !app.input.contains(' ') {
                let idx = app.selected_slash_index.min(visible_cmds.len() - 1);
                let chosen = visible_cmds[idx];
                if chosen.usage.contains('<') || chosen.usage.contains('[') {
                    // Command takes args -> if exact name already typed, run it; else fill name + space
                    if app.input == chosen.name {
                        app.input.clone()
                    } else {
                        app.input = format!("{} ", chosen.name);
                        app.cursor_char = app.input.chars().count();
                        app.selected_slash_index = 0;
                        return false;
                    }
                } else {
                    chosen.usage.to_string()
                }
            } else {
                app.input.trim().to_string()
            };

            app.clear_input();
            if submitted.is_empty() {
                return false;
            }
            app.remember_history(&submitted);

            if submitted.starts_with('/') {
                return app.execute_slash_command(&submitted).await;
            }
            if app.is_busy {
                app.pending_inputs.push_back(submitted);
            } else {
                app.start_turn(submitted);
            }
        }
        KeyCode::Char(c) => {
            let b = char_to_byte(&app.input, app.cursor_char);
            app.input.insert(b, c);
            app.cursor_char += 1;
            app.selected_slash_index = 0;
        }
        _ => {}
    }
    false
}

fn handle_permission_key(app: &mut AppState, key: KeyEvent) {
    let Some(mut pending) = app.pending_approval.take() else {
        return;
    };
    if pending.modal.feedback_mode {
        match key.code {
            KeyCode::Esc => {
                pending.modal.feedback_mode = false;
                app.pending_approval = Some(pending);
            }
            KeyCode::Backspace => {
                pending.modal.feedback_input.pop();
                app.pending_approval = Some(pending);
            }
            KeyCode::Enter => {
                let _ = pending.responder.send(ApprovalDecision::Deny);
            }
            KeyCode::Char(c) => {
                pending.modal.feedback_input.push(c);
                app.pending_approval = Some(pending);
            }
            _ => app.pending_approval = Some(pending),
        }
        return;
    }

    match key.code {
        KeyCode::Up => {
            pending.modal.selected = pending
                .modal
                .selected
                .checked_sub(1)
                .unwrap_or(PERMISSION_CHOICES.len() - 1);
            app.pending_approval = Some(pending);
        }
        KeyCode::Down => {
            pending.modal.selected = (pending.modal.selected + 1) % PERMISSION_CHOICES.len();
            app.pending_approval = Some(pending);
        }
        KeyCode::PageUp => {
            pending.modal.details_scroll = pending.modal.details_scroll.saturating_sub(5);
            app.pending_approval = Some(pending);
        }
        KeyCode::PageDown => {
            pending.modal.details_scroll = pending.modal.details_scroll.saturating_add(5);
            app.pending_approval = Some(pending);
        }
        KeyCode::Char('v') | KeyCode::Char('V') => {
            pending.modal.details_expanded = !pending.modal.details_expanded;
            app.pending_approval = Some(pending);
        }
        KeyCode::Char('o') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            pending.modal.details_expanded = !pending.modal.details_expanded;
            app.pending_approval = Some(pending);
        }
        KeyCode::Char('1') | KeyCode::Char('y') | KeyCode::Char('Y') => {
            let _ = pending.responder.send(ApprovalDecision::AllowOnce);
        }
        KeyCode::Char('2') | KeyCode::Char('s') | KeyCode::Char('S') => {
            let _ = pending.responder.send(ApprovalDecision::AllowSession);
        }
        KeyCode::Char('3') | KeyCode::Char('t') | KeyCode::Char('T') => {
            let _ = pending.responder.send(ApprovalDecision::AllowTask);
        }
        KeyCode::Char('4') | KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
            let _ = pending.responder.send(ApprovalDecision::Deny);
        }
        KeyCode::Enter => {
            let dec = PERMISSION_CHOICES[pending.modal.selected].decision;
            let _ = pending.responder.send(dec);
        }
        _ => app.pending_approval = Some(pending),
    }
}

fn handle_resume_picker_key(app: &mut AppState, key: KeyEvent) {
    let Some(mut picker) = app.resume_picker.take() else {
        return;
    };
    match key.code {
        KeyCode::Esc => {}
        KeyCode::Up if !picker.sessions.is_empty() => {
            picker.selected = picker
                .selected
                .checked_sub(1)
                .unwrap_or(picker.sessions.len() - 1);
            app.resume_picker = Some(picker);
        }
        KeyCode::Down if !picker.sessions.is_empty() => {
            picker.selected = (picker.selected + 1) % picker.sessions.len();
            app.resume_picker = Some(picker);
        }
        KeyCode::Char('d') if !picker.sessions.is_empty() => {
            let sid = picker.sessions[picker.selected].session_id.clone();
            let store = SessionStore::new(app.paths.clone());
            let _ = store.delete_session(&sid);
            picker.sessions.remove(picker.selected);
            if picker.selected >= picker.sessions.len() && !picker.sessions.is_empty() {
                picker.selected = picker.sessions.len() - 1;
            }
            app.resume_picker = Some(picker);
        }
        KeyCode::Enter if !picker.sessions.is_empty() => {
            let sid = picker.sessions[picker.selected].session_id.clone();
            let store = SessionStore::new(app.paths.clone());
            match store.load_session(&sid) {
                Ok(loaded) => app.rebuild_transcript_from_session(loaded),
                Err(e) => {
                    app.push_entry(
                        EntryKind::Assistant,
                        format!("恢复会话失败：{e}"),
                        EntryStatus::Error,
                        None,
                        None,
                    );
                }
            }
        }
        _ => app.resume_picker = Some(picker),
    }
}

fn handle_settings_picker_key(app: &mut AppState, key: KeyEvent) {
    let Some(mut picker) = app.settings_picker.take() else {
        return;
    };
    match key.code {
        KeyCode::Esc => {}
        KeyCode::Up if !picker.options.is_empty() => {
            picker.selected = picker
                .selected
                .checked_sub(1)
                .unwrap_or(picker.options.len() - 1);
            app.settings_picker = Some(picker);
        }
        KeyCode::Down if !picker.options.is_empty() => {
            picker.selected = (picker.selected + 1) % picker.options.len();
            app.settings_picker = Some(picker);
        }
        KeyCode::Char('s') | KeyCode::Char('S')
            if picker.kind != SettingsPickerKind::Permissions =>
        {
            picker.persist = !picker.persist;
            app.settings_picker = Some(picker);
        }
        KeyCode::Enter if !picker.options.is_empty() => {
            let chosen = picker.options[picker.selected].clone();
            match picker.kind {
                SettingsPickerKind::Permissions => {
                    if let Ok(mode) = AccessMode::parse(&chosen.value) {
                        app.permissions.set_access_mode(mode);
                        app.persist_session();
                        app.push_entry(
                            EntryKind::Assistant,
                            format!("权限模式：**{}** √", chosen.label),
                            EntryStatus::Success,
                            None,
                            None,
                        );
                    }
                }
                SettingsPickerKind::Provider => {
                    app.apply_provider_selection(&chosen.value, picker.persist);
                }
                SettingsPickerKind::Model => {
                    app.apply_model_override(&chosen.value, picker.persist);
                }
                SettingsPickerKind::Effort => {
                    app.effort = chosen.value.clone();
                    if picker.persist {
                        let mut updates = Map::new();
                        updates.insert("reasoningEffort".into(), json!(chosen.value));
                        let _ = save_settings_updates(&app.paths, &updates);
                    }
                    app.push_entry(
                        EntryKind::Assistant,
                        format!("思考强度：**{}**（`{}`）√", chosen.label, chosen.value),
                        EntryStatus::Success,
                        None,
                        None,
                    );
                }
            }
        }
        _ => app.settings_picker = Some(picker),
    }
}

fn handle_wizard_key(app: &mut AppState, key: KeyEvent) {
    let Some(mut wiz) = app.provider_wizard.take() else {
        return;
    };
    if key.code == KeyCode::Esc
        || (key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c'))
    {
        return;
    }
    if key.modifiers.contains(KeyModifiers::ALT) && key.code == KeyCode::Left {
        wiz.move_to(wiz.step.saturating_sub(1));
        app.provider_wizard = Some(wiz);
        return;
    }

    match wiz.current_field() {
        "authType" => match key.code {
            KeyCode::Up | KeyCode::Down => {
                wiz.auth_selected = 1 - wiz.auth_selected;
                app.provider_wizard = Some(wiz);
            }
            KeyCode::Enter => {
                wiz.auth_type = if wiz.auth_selected == 0 {
                    "bearer".into()
                } else {
                    "api_key".into()
                };
                wiz.move_to(wiz.step + 1);
                app.provider_wizard = Some(wiz);
            }
            _ => app.provider_wizard = Some(wiz),
        },
        "review" => match key.code {
            KeyCode::Enter => {
                let mut entry = Map::new();
                entry.insert("name".into(), json!(wiz.name));
                entry.insert("baseUrl".into(), json!(wiz.base_url));
                entry.insert("authType".into(), json!(wiz.auth_type));
                entry.insert("apiKey".into(), json!(wiz.api_key));
                entry.insert("model".into(), json!(wiz.model));

                let mut providers_patch = Map::new();
                providers_patch.insert(wiz.provider_id.clone(), Value::Object(entry));

                let mut updates = Map::new();
                updates.insert("provider".into(), json!(wiz.provider_id));
                updates.insert("model".into(), json!(wiz.model));
                updates.insert("providers".into(), Value::Object(providers_patch));

                match save_provider_settings(&app.paths, &wiz.provider_id, updates) {
                    Ok(()) => {
                        app.reload_runtime_config();
                        app.push_entry(
                            EntryKind::Assistant,
                            format!("已保存服务商 **{}**（模型 `{}`）√", wiz.name, wiz.model),
                            EntryStatus::Success,
                            None,
                            None,
                        );
                    }
                    Err(e) => {
                        wiz.error = format!("保存失败：{e}");
                        app.provider_wizard = Some(wiz);
                    }
                }
            }
            _ => app.provider_wizard = Some(wiz),
        },
        field => match key.code {
            KeyCode::Backspace => {
                if wiz.cursor > 0 {
                    let s = char_to_byte(&wiz.text, wiz.cursor - 1);
                    let e = char_to_byte(&wiz.text, wiz.cursor);
                    wiz.text.drain(s..e);
                    wiz.cursor -= 1;
                }
                app.provider_wizard = Some(wiz);
            }
            KeyCode::Left => {
                wiz.cursor = wiz.cursor.saturating_sub(1);
                app.provider_wizard = Some(wiz);
            }
            KeyCode::Right => {
                wiz.cursor = (wiz.cursor + 1).min(wiz.text.chars().count());
                app.provider_wizard = Some(wiz);
            }
            KeyCode::Enter => {
                let val = wiz.text.trim().to_string();
                if val.is_empty() {
                    wiz.error = "该项不能为空".into();
                    app.provider_wizard = Some(wiz);
                    return;
                }
                match field {
                    "name" => wiz.name = val,
                    "baseUrl" => wiz.base_url = val,
                    "apiKey" => wiz.api_key = val,
                    "model" => wiz.model = val,
                    _ => {}
                }
                let next = (wiz.step + 1).min(WIZARD_FIELDS.len() - 1);
                wiz.move_to(next);
                app.provider_wizard = Some(wiz);
            }
            KeyCode::Char(c) => {
                let b = char_to_byte(&wiz.text, wiz.cursor);
                wiz.text.insert(b, c);
                wiz.cursor += 1;
                app.provider_wizard = Some(wiz);
            }
            _ => app.provider_wizard = Some(wiz),
        },
    }
}

fn summarize_tool_input(tool_name: &str, input: &Value) -> String {
    if let Some(obj) = input.as_object() {
        for key in [
            "path",
            "command",
            "pattern",
            "query",
            "url",
            "subcommand",
            "action",
        ] {
            if let Some(s) = obj.get(key).and_then(Value::as_str) {
                return s.to_string();
            }
        }
        if let Some(arr) = obj.get("argv").and_then(Value::as_array) {
            return arr
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" ");
        }
    }
    tool_name.to_string()
}

fn delete_prev_word(input: &mut String, cursor: &mut usize) {
    if *cursor == 0 {
        return;
    }
    let chars: Vec<char> = input.chars().collect();
    let mut new_cur = (*cursor).min(chars.len());
    while new_cur > 0 && chars[new_cur - 1].is_whitespace() {
        new_cur -= 1;
    }
    while new_cur > 0 && !chars[new_cur - 1].is_whitespace() {
        new_cur -= 1;
    }
    let start = char_to_byte(input, new_cur);
    let end = char_to_byte(input, *cursor);
    input.drain(start..end);
    *cursor = new_cur;
}

fn load_prompt_history(paths: &ConfigPaths) -> Vec<String> {
    let Ok(raw) = std::fs::read_to_string(paths.history_path()) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(&raw).unwrap_or_default()
}

fn save_prompt_history(paths: &ConfigPaths, history: &[String]) {
    let tail: Vec<&String> = history.iter().rev().take(200).rev().collect();
    let _ = atomic_write_json(&paths.history_path(), &tail);
}

fn save_settings_updates(paths: &ConfigPaths, updates: &Map<String, Value>) -> Result<(), String> {
    let existing = read_json_object(&paths.settings_path()).map_err(|e| e.to_string())?;
    let merged = merge_settings(&existing, updates);
    atomic_write_json(&paths.settings_path(), &Value::Object(merged)).map_err(|e| e.to_string())
}

fn save_provider_settings(
    paths: &ConfigPaths,
    provider_id: &str,
    updates: Map<String, Value>,
) -> Result<(), String> {
    let mut existing = read_json_object(&paths.settings_path()).map_err(|e| e.to_string())?;
    let mut providers = existing
        .get("providers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(new_p) = updates
        .get("providers")
        .and_then(Value::as_object)
        .and_then(|m| m.get(provider_id))
    {
        providers.insert(provider_id.to_string(), new_p.clone());
    }
    existing.insert("providers".into(), Value::Object(providers));
    if let Some(p) = updates.get("provider") {
        existing.insert("provider".into(), p.clone());
    }
    if let Some(m) = updates.get("model") {
        existing.insert("model".into(), m.clone());
    }
    atomic_write_json(&paths.settings_path(), &Value::Object(existing)).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_layout::strip_ansi;

    #[test]
    fn renders_home_and_stream_frames_with_exact_brand_and_activity_folding() {
        let tmp = std::env::temp_dir().join("pepsicode-tui-frame-test");
        let _ = std::fs::create_dir_all(&tmp);
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut app = AppState::new(tmp.clone(), ConfigPaths::from_home(&tmp), tx);

        // 1a. Unconfigured home frame shows config notice + brand + composer + BUILD
        let home_notice = app.render_frame(100, 28);
        assert_eq!(home_notice.len(), 28);
        let notice_plain = strip_ansi(&home_notice.join("\n"));
        assert!(notice_plain.contains("█▀▀█ █▀▀ █▀▀█ █▀▀ ▀█▀"));
        assert!(notice_plain.contains("/provider"));
        assert!(notice_plain.contains("Ask anything..."));
        assert!(notice_plain.contains("BUILD"));

        // 1b. Configured home frame shows 快速开始 + quick command hints
        app.config_notice = None;
        let home = app.render_frame(100, 28);
        assert_eq!(home.len(), 28);
        let joined = strip_ansi(&home.join("\n"));
        assert!(joined.contains("█▀▀█ █▀▀ █▀▀█ █▀▀ ▀█▀"));
        assert!(joined.contains("快速开始"));
        assert!(joined.contains("Ask anything..."));
        assert!(joined.contains("BUILD"));

        // 1c. Typing '/' opens upward slash command menu
        app.input = "/p".into();
        app.cursor_char = 2;
        let slash_frame = strip_ansi(&app.render_frame(100, 28).join("\n"));
        assert!(slash_frame.contains("/provider"));
        assert!(slash_frame.contains("/plan"));
        app.input.clear();
        app.cursor_char = 0;

        // 2. Stream frame folds finished tool + thinking run into Activity header
        app.push_entry(
            EntryKind::User,
            "check main.rs",
            EntryStatus::Normal,
            None,
            None,
        );
        app.push_entry(
            EntryKind::Thinking,
            "need to read file",
            EntryStatus::Success,
            None,
            None,
        );
        app.push_entry(
            EntryKind::Tool,
            "1: fn main() {}",
            EntryStatus::Success,
            Some("read_file".into()),
            Some("main.rs".into()),
        );
        app.push_entry(
            EntryKind::Assistant,
            "### Done\nChecked `main.rs`.",
            EntryStatus::Success,
            None,
            None,
        );

        let stream = app.render_frame(120, 30);
        let stream_plain = strip_ansi(&stream.join("\n"));
        assert!(stream_plain.contains("▸ Activity"));
        assert!(stream_plain.contains("1 tool · 1 thought"));
        assert!(stream_plain.contains("◆ pepsicode"));

        // Ctrl+O toggles Activity expanded
        app.toggle_latest_activity_group();
        let expanded = strip_ansi(&app.render_frame(120, 30).join("\n"));
        assert!(expanded.contains("▾ Activity"));
        assert!(expanded.contains("Read file"));

        // 3. Context window status stays stable across partial/zero UsageUpdate events
        app.apply_signal(UiSignal::Agent(AgentEvent::UsageUpdate(Usage {
            input_tokens: 6400,
            output_tokens: 120,
            cache_read_tokens: 6400,
            cache_write_tokens: 0,
        })));
        let status_before = strip_ansi(&app.composer_status_lines(100, false).join("\n"));
        assert!(status_before.contains("上下文 10.0%"));
        assert!(status_before.contains("缓存命中 50.0%"));

        // A subsequent step's message_start/message_delta with 0 input tokens must NOT clear it
        app.apply_signal(UiSignal::Agent(AgentEvent::UsageUpdate(Usage {
            input_tokens: 0,
            output_tokens: 30,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        })));
        let status_after_zero = strip_ansi(&app.composer_status_lines(100, false).join("\n"));
        assert!(status_after_zero.contains("上下文 10.0%"));
        assert!(status_after_zero.contains("缓存命中 50.0%"));

        // Narrow terminal falls back to compact Ctx instead of dropping context display
        let narrow_status = strip_ansi(&app.composer_status_lines(46, false).join("\n"));
        assert!(narrow_status.contains("Ctx 10%") || narrow_status.contains("上下文 10.0%"));
    }
}
