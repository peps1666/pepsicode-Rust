//! Transcript entries, raised user cards, semantic tool activity rails, and
//! collapsible finished `Activity` groups (`Ctrl+O` / click to expand).
//!
//! 1:1 port of `pepsicode/tui/transcript.py` and `stream_renderer.py`.

use std::collections::{HashMap, HashSet};

use pepsicode_protocol::parse_assistant_text;

use crate::diff_render::style_diff_lines;
use crate::markdown::render_markdownish;
use crate::text_layout::{
    paint_row, string_display_width, strip_ansi, truncate_path_middle, truncate_plain, wrap_text,
};
use crate::theme::{
    ACCENT, BOLD, BORDER, BRAND_LIME, BRIGHT_RED, BRIGHT_WHITE, CYAN, DIFF_ADD_BG, DIFF_DEL_BG,
    GREEN, ICON_DOT, ITALIC, RED, RESET, SUBTLE, TEXT_FAINT, USER_BG, YELLOW,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    User,
    Assistant,
    Progress,
    Thinking,
    Tool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryStatus {
    Normal,
    Running,
    Success,
    Error,
}

#[derive(Debug, Clone)]
pub struct TranscriptEntry {
    pub id: usize,
    pub kind: EntryKind,
    pub body: String,
    pub tool_name: Option<String>,
    pub tool_summary: Option<String>,
    pub status: EntryStatus,
}

fn tool_label(name: &str) -> &str {
    match name {
        "read_file" => "Read file",
        "write_file" => "Write file",
        "edit_file" => "Edit file",
        "multi_edit" => "Multi edit",
        "notebook_edit" => "Notebook edit",
        "delete_file" => "Delete file",
        "run_command" => "Run command",
        "grep_files" => "Search files",
        "list_files" => "List files",
        "file_tree" => "Explore files",
        "git" => "Git",
        "worktree" => "Worktree",
        "web_fetch" => "Fetch page",
        "web_search" => "Web search",
        "todo_write" => "Update todos",
        "execution_status" => "Execution status",
        "exit_plan_mode" => "Exit plan mode",
        "task" => "Run agent",
        other => other,
    }
}

fn is_diff_tool(name: &str) -> bool {
    matches!(
        name,
        "edit_file" | "multi_edit" | "write_file" | "notebook_edit"
    )
}

fn is_path_tool(name: &str) -> bool {
    matches!(
        name,
        "read_file"
            | "write_file"
            | "edit_file"
            | "multi_edit"
            | "delete_file"
            | "list_files"
            | "file_tree"
    )
}

fn looks_like_diff(lines: &[String]) -> bool {
    let has_hdr = lines
        .iter()
        .any(|l| l.starts_with("--- ") || l.starts_with("+++ ") || l.starts_with("@@ "));
    let has_hunk = lines.iter().any(|l| {
        (l.starts_with('+') || l.starts_with('-')) && !l.starts_with("+++") && !l.starts_with("---")
    });
    has_hdr && has_hunk
}

/// Raised dark card with `BRAND_LIME ▎` left accent stripe (`transcript._render_user_card`).
pub fn render_user_card(body: &str, cols: usize) -> Vec<String> {
    let width = cols.saturating_sub(1).max(8);
    let body_width = width.saturating_sub(5).max(2);
    let stripe = format!("{BRAND_LIME}▎{RESET}");
    let edge = paint_row(&stripe, width, USER_BG);
    let mut rows = vec![edge.clone()];
    let raw_lines: Vec<&str> = if body.is_empty() {
        vec![""]
    } else {
        body.split('\n').collect()
    };
    for raw in raw_lines {
        for part in wrap_text(raw, body_width) {
            if part.is_empty() {
                rows.push(edge.clone());
            } else {
                rows.push(paint_row(&format!("{stripe}  {part}"), width, USER_BG));
            }
        }
    }
    rows.push(edge);
    rows
}

fn render_tool_activity(entry: &TranscriptEntry, cols: usize) -> Vec<String> {
    let cols = cols.max(8);
    let name = entry.tool_name.as_deref().unwrap_or("tool");
    let label = tool_label(name);
    let running = entry.status == EntryStatus::Running;
    let failed = entry.status == EntryStatus::Error;
    let (color, icon, status_label) = match entry.status {
        EntryStatus::Running => (YELLOW, "◌", "running"),
        EntryStatus::Error => (BRIGHT_RED, "✖", "failed"),
        EntryStatus::Success => (BRAND_LIME, "✓", "done"),
        EntryStatus::Normal => (SUBTLE, "·", ""),
    };

    let summary = entry
        .tool_summary
        .as_deref()
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    let available = cols.saturating_sub(1).max(1);
    let right = if !status_label.is_empty() {
        format!("{color}{status_label}{RESET}")
    } else {
        String::new()
    };
    let right_w = string_display_width(&right);
    let left_budget = available.saturating_sub(right_w + usize::from(!right.is_empty()) * 2);

    let mut left = format!("  {color}{icon}{RESET} {BOLD}{label}{RESET}");
    let lead_w = string_display_width(&left);
    if !summary.is_empty() && left_budget > lead_w + 6 {
        let target_budget = left_budget - lead_w - 2;
        let raw_target = if name == "run_command" && !summary.starts_with('$') {
            format!("$ {summary}")
        } else {
            summary.clone()
        };
        let target = if is_path_tool(name) {
            truncate_path_middle(&raw_target, target_budget)
        } else {
            truncate_plain(&raw_target, target_budget)
        };
        let style = if name == "run_command" {
            ACCENT
        } else if is_path_tool(name) {
            CYAN
        } else {
            SUBTLE
        };
        left.push_str(&format!("  {style}{target}{RESET}"));
    }
    left = truncate_plain(&left, left_budget);
    let header = if right.is_empty() {
        left
    } else {
        let gap = available
            .saturating_sub(string_display_width(&left) + right_w)
            .clamp(2, 4);
        format!("{left}{}{right}", " ".repeat(gap))
    };

    if running {
        return vec![header];
    }

    let content_width = cols.saturating_sub(5).max(1);
    let rail = if failed { BRIGHT_RED } else { BORDER };

    let mut raw_lines: Vec<String> = entry
        .body
        .lines()
        .map(|l| strip_ansi(l).replace('\t', "    "))
        .collect();
    while raw_lines.first().is_some_and(|l| l.trim().is_empty()) {
        raw_lines.remove(0);
    }
    while raw_lines.last().is_some_and(|l| l.trim().is_empty()) {
        raw_lines.pop();
    }
    if raw_lines.is_empty() {
        return vec![header, format!("  {rail}╰{RESET} {SUBTLE}No output{RESET}")];
    }

    let max_rows = if failed { 8 } else { 6 };
    let is_diff = is_diff_tool(name) || looks_like_diff(&raw_lines);
    let mut lines = vec![header];
    let mut shown = 0usize;
    let mut truncated = false;

    if is_diff {
        for (styled_line, bg) in style_diff_lines(&raw_lines) {
            for part in wrap_text(&styled_line, content_width) {
                if shown >= max_rows {
                    truncated = true;
                    break;
                }
                let clipped = truncate_plain(&part, content_width);
                let painted = if bg.is_empty() {
                    clipped
                } else {
                    paint_row(&clipped, content_width, bg)
                };
                lines.push(format!("  {rail}│{RESET} {painted}"));
                shown += 1;
            }
            if truncated {
                break;
            }
        }
    } else {
        for raw in &raw_lines {
            let trimmed = raw.trim_start();
            let (fg, bg) = if trimmed.starts_with("ERROR:")
                || trimmed.starts_with("Error:")
                || trimmed.starts_with("error:")
            {
                (BRIGHT_RED, "")
            } else if is_diff_tool(name) && trimmed.starts_with('+') {
                (GREEN, DIFF_ADD_BG)
            } else if is_diff_tool(name) && trimmed.starts_with('-') {
                (RED, DIFF_DEL_BG)
            } else {
                (SUBTLE, "")
            };
            for part in wrap_text(raw, content_width) {
                if shown >= max_rows {
                    truncated = true;
                    break;
                }
                let styled = format!("{fg}{}{RESET}", truncate_plain(&part, content_width));
                let painted = if bg.is_empty() {
                    styled
                } else {
                    paint_row(&styled, content_width, bg)
                };
                lines.push(format!("  {rail}│{RESET} {painted}"));
                shown += 1;
            }
            if truncated {
                break;
            }
        }
    }

    if truncated {
        let hint = truncate_plain(
            "… output continues · /transcript-save <path>",
            content_width,
        );
        lines.push(format!("  {rail}╰{RESET} {SUBTLE}{hint}{RESET}"));
    }
    lines
}

fn render_single_entry(entry: &TranscriptEntry, cols: usize) -> Vec<String> {
    let mut out = Vec::new();
    match entry.kind {
        EntryKind::User => {
            out.extend(render_user_card(&entry.body, cols));
            out.push(String::new());
        }
        EntryKind::Assistant => {
            if entry.status == EntryStatus::Error {
                out.push(format!(
                    "  {BRIGHT_RED}✖{RESET} {BRIGHT_RED}{BOLD}Error{RESET}"
                ));
            } else {
                out.push(format!(
                    "  {BRAND_LIME}◆{RESET} {BRIGHT_WHITE}{BOLD}pepsi{BRAND_LIME}code{RESET}"
                ));
            }
            let (content, _) = parse_assistant_text(&entry.body);
            let width = cols.saturating_sub(4).max(2);
            for line in render_markdownish(&content, width) {
                out.push(format!("  {line}"));
            }
            out.push(String::new());
        }
        EntryKind::Progress => {
            let (content, _) = parse_assistant_text(&entry.body);
            for (idx, line) in content.lines().enumerate() {
                for (p_idx, part) in wrap_text(line, cols.saturating_sub(5).max(2))
                    .into_iter()
                    .enumerate()
                {
                    let marker = if idx == 0 && p_idx == 0 {
                        format!("{ACCENT}{ICON_DOT}{RESET} ")
                    } else {
                        "  ".to_string()
                    };
                    out.push(format!("  {marker}{SUBTLE}{part}{RESET}"));
                }
            }
            out.push(String::new());
        }
        EntryKind::Thinking => {
            let label = if entry.status == EntryStatus::Running {
                "Thinking…"
            } else {
                "Thought"
            };
            out.push(format!("  {ACCENT}✻{RESET} {SUBTLE}{ITALIC}{label}{RESET}"));
            for line in entry.body.lines() {
                for part in wrap_text(line, cols.saturating_sub(6).max(2)) {
                    out.push(format!("    {SUBTLE}{ITALIC}{part}{RESET}"));
                }
            }
            out.push(String::new());
        }
        EntryKind::Tool => {
            out.extend(render_tool_activity(entry, cols));
            out.push(String::new());
        }
    }
    out
}

fn render_activity_header(group: &[&TranscriptEntry], expanded: bool, cols: usize) -> String {
    let tools = group.iter().filter(|e| e.kind == EntryKind::Tool).count();
    let thoughts = group.len() - tools;
    let failed = group
        .iter()
        .filter(|e| e.status == EntryStatus::Error)
        .count();
    let mut parts = Vec::new();
    if tools > 0 {
        parts.push(format!(
            "{SUBTLE}{tools} tool{}{RESET}",
            if tools == 1 { "" } else { "s" }
        ));
    }
    if thoughts > 0 {
        parts.push(format!(
            "{SUBTLE}{thoughts} thought{}{RESET}",
            if thoughts == 1 { "" } else { "s" }
        ));
    }
    if failed > 0 {
        parts.push(format!("{BRIGHT_RED}{failed} failed{RESET}"));
    }
    let summary = parts.join(&format!(" {TEXT_FAINT}·{RESET} "));
    let arrow = if expanded { "▾" } else { "▸" };
    let hint = if expanded {
        "click/ctrl+o to collapse"
    } else {
        "click/ctrl+o to expand"
    };
    let line = format!(
        "  {BRAND_LIME}{arrow}{RESET} {BRIGHT_WHITE}{BOLD}Activity{RESET}  {summary}  {TEXT_FAINT}{hint}{RESET}"
    );
    truncate_plain(&line, cols)
}

pub struct RenderedTranscript {
    pub lines: Vec<String>,
    /// Maps rendered line index -> group_id (first entry id of a foldable Activity group).
    pub activity_headers: HashMap<usize, usize>,
    pub finished_group_ids: Vec<usize>,
}

/// Render the full conversation transcript with automatic collapsing of finished
/// thinking/progress/tool runs into clickable/Ctrl+O `Activity` headers.
pub fn render_stream_transcript(
    entries: &[TranscriptEntry],
    cols: usize,
    expanded_groups: &HashSet<usize>,
    streaming_entry_id: Option<usize>,
) -> RenderedTranscript {
    let mut lines = Vec::new();
    let mut activity_headers = HashMap::new();
    let mut finished_group_ids = Vec::new();

    let is_activity = |e: &TranscriptEntry| {
        matches!(
            e.kind,
            EntryKind::Progress | EntryKind::Thinking | EntryKind::Tool
        )
    };

    let mut run: Vec<&TranscriptEntry> = Vec::new();
    for entry in entries {
        if is_activity(entry) {
            run.push(entry);
            continue;
        }
        if !run.is_empty() {
            let answered =
                entry.kind == EntryKind::Assistant && Some(entry.id) != streaming_entry_id;
            let all_settled = run.iter().all(|e| e.status != EntryStatus::Running);
            if answered && all_settled {
                let group_id = run[0].id;
                finished_group_ids.push(group_id);
                let expanded = expanded_groups.contains(&group_id);
                activity_headers.insert(lines.len(), group_id);
                lines.push(render_activity_header(&run, expanded, cols));
                lines.push(String::new());
                if expanded {
                    for item in &run {
                        lines.extend(render_single_entry(item, cols));
                    }
                }
            } else {
                for item in &run {
                    lines.extend(render_single_entry(item, cols));
                }
            }
            run.clear();
        }
        lines.extend(render_single_entry(entry, cols));
    }
    for item in run {
        lines.extend(render_single_entry(item, cols));
    }

    RenderedTranscript {
        lines,
        activity_headers,
        finished_group_ids,
    }
}
