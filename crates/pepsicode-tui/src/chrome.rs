//! Terminal chrome primitives: rounded boxes, progress bars, slash command menu,
//! centered modals, and zero-flicker synchronized differential `FrameRenderer`.
//!
//! 1:1 port of `pepsicode/tui/chrome.py` and `pepsicode/tui/screen.py`.

use std::io::{self, Write};

use crate::text_layout::{pad_plain, paint_row, string_display_width, truncate_plain};
use crate::theme::{
    ACCENT, BOLD, BORDER, BORDER_DIM, BRAND_LIME, BRIGHT_RED, BRIGHT_WHITE, HIGHLIGHT_BG,
    ICON_ARROW, PROGRESS_TRACK_BG, RESET, SUBTLE, TEXT, YELLOW,
};

pub const SPINNER_FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn spinner_char(frame: usize) -> &'static str {
    SPINNER_FRAMES[frame % SPINNER_FRAMES.len()]
}

const BAR_BLOCKS: [&str; 9] = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉", "█"];

/// Compact horizontal utilization bar matching `chrome.render_progress_bar`.
pub fn render_progress_bar(percent: f64, width: usize) -> String {
    let width = width.max(2);
    let clamped = percent.clamp(0.0, 100.0);
    let total_eighths = width * 8;
    let units = if clamped < 1.0 {
        0
    } else {
        ((clamped / 100.0 * total_eighths as f64).round() as usize).clamp(1, total_eighths)
    };
    let full = units / 8;
    let rem = units % 8;
    let partial = BAR_BLOCKS[rem];
    let color = if clamped >= 85.0 {
        BRIGHT_RED
    } else if clamped >= 65.0 {
        YELLOW
    } else {
        BRAND_LIME
    };
    let empty = width.saturating_sub(full + usize::from(rem > 0));
    format!(
        "{PROGRESS_TRACK_BG}{color}{}{partial}{}{RESET}",
        "█".repeat(full),
        " ".repeat(empty)
    )
}

pub fn render_divider(width: usize, label: &str) -> String {
    let width = width.max(1);
    if label.is_empty() || width < 8 {
        return format!("{BORDER_DIM}{}{RESET}", "─".repeat(width));
    }
    let tag = truncate_plain(&format!(" {label} "), width.saturating_sub(4).max(1));
    let remaining = width.saturating_sub(string_display_width(&tag));
    let left = remaining.min(2);
    let right = remaining.saturating_sub(left);
    format!(
        "{BORDER_DIM}{}{RESET}{SUBTLE}{tag}{RESET}{BORDER_DIM}{}{RESET}",
        "─".repeat(left),
        "─".repeat(right)
    )
}

fn box_edge(
    left_ch: &str,
    right_ch: &str,
    inner_w: usize,
    left_label: &str,
    right_label: &str,
    border_color: &str,
) -> String {
    if left_label.is_empty() && right_label.is_empty() {
        return format!(
            "{border_color}{left_ch}{}{right_ch}{RESET}",
            "─".repeat(inner_w)
        );
    }

    if !left_label.is_empty() && !right_label.is_empty() && inner_w >= 11 {
        let right_raw = format!(" {right_label} ");
        let max_right = string_display_width(&right_raw).min(((inner_w - 3) / 2).max(4));
        let right_txt = truncate_plain(&right_raw, max_right);
        let right_w = string_display_width(&right_txt);
        let max_left = inner_w.saturating_sub(3 + right_w);
        if max_left >= 4 {
            let left_txt = truncate_plain(&format!(" {left_label} "), max_left);
            let left_w = string_display_width(&left_txt);
            let mid_dashes = inner_w.saturating_sub(2 + left_w + right_w).max(1);
            return format!(
                "{border_color}{left_ch}─{RESET}{left_txt}{RESET}{border_color}{}{RESET}{right_txt}{RESET}{border_color}─{right_ch}{RESET}",
                "─".repeat(mid_dashes)
            );
        }
    }

    if !left_label.is_empty() {
        let max_left = inner_w.saturating_sub(2);
        if max_left >= 4 {
            let left_txt = truncate_plain(&format!(" {left_label} "), max_left);
            let left_w = string_display_width(&left_txt);
            let right_dashes = inner_w.saturating_sub(1 + left_w).max(1);
            return format!(
                "{border_color}{left_ch}─{RESET}{left_txt}{RESET}{border_color}{}{right_ch}{RESET}",
                "─".repeat(right_dashes)
            );
        }
    }

    if !right_label.is_empty() {
        let max_right = inner_w.saturating_sub(2);
        if max_right >= 4 {
            let right_txt = truncate_plain(&format!(" {right_label} "), max_right);
            let right_w = string_display_width(&right_txt);
            let left_dashes = inner_w.saturating_sub(1 + right_w).max(1);
            return format!(
                "{border_color}{left_ch}{}{RESET}{right_txt}{RESET}{border_color}─{right_ch}{RESET}",
                "─".repeat(left_dashes)
            );
        }
    }

    format!(
        "{border_color}{left_ch}{}{right_ch}{RESET}",
        "─".repeat(inner_w)
    )
}

/// Render lines inside a CJK-safe rounded card box (`╭─╮│╰─╯`).
pub fn render_box(
    lines: &[String],
    width: usize,
    title: &str,
    right_title: &str,
    footer: &str,
    border_color: &str,
) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    if width < 10 {
        let mut out = Vec::new();
        if !title.is_empty() {
            out.push(truncate_plain(title, width));
        }
        for line in lines {
            out.push(truncate_plain(line, width));
        }
        if !footer.is_empty() {
            out.push(truncate_plain(footer, width));
        }
        return out;
    }

    let inner_w = width - 2;
    let pad_x = if inner_w >= 3 { 1 } else { 0 };
    let content_w = inner_w.saturating_sub(2 * pad_x).max(1);
    let pad_str = " ".repeat(pad_x);

    let mut res = Vec::with_capacity(lines.len() + 2);
    res.push(box_edge(
        "╭",
        "╮",
        inner_w,
        title,
        right_title,
        border_color,
    ));
    for line in lines {
        let clipped = truncate_plain(line, content_w);
        let cell = format!("{pad_str}{}{pad_str}", pad_plain(&clipped, content_w));
        res.push(format!(
            "{border_color}│{RESET}{cell}{RESET}{border_color}│{RESET}"
        ));
    }
    res.push(box_edge("╰", "╯", inner_w, footer, "", border_color));
    res
}

/// Center a modal box horizontally and gently vertically within `(cols, rows)`.
pub fn center_box_frame(box_lines: &[String], cols: usize, rows: usize) -> Vec<String> {
    let usable_cols = cols.saturating_sub(1).max(1);
    let rows = rows.max(1);
    let box_w = box_lines
        .iter()
        .map(|l| string_display_width(l))
        .max()
        .unwrap_or(0);
    let left_pad = usable_cols.saturating_sub(box_w) / 2;
    let pad = " ".repeat(left_pad);
    let padded: Vec<String> = box_lines
        .iter()
        .map(|l| {
            if left_pad > 0 {
                format!("{pad}{l}")
            } else {
                l.clone()
            }
        })
        .collect();

    if padded.len() >= rows {
        return padded
            .into_iter()
            .take(rows)
            .map(|l| truncate_plain(&l, usable_cols))
            .collect();
    }

    let top_pad = if rows >= padded.len() + 4 {
        ((rows - padded.len()) / 3).min(3)
    } else {
        0
    };
    let mut frame = vec![String::new(); top_pad];
    frame.extend(padded);
    while frame.len() < rows {
        frame.push(String::new());
    }
    frame
        .into_iter()
        .take(rows)
        .map(|l| truncate_plain(&l, usable_cols))
        .collect()
}

pub struct SlashMenuEntry<'a> {
    pub usage: &'a str,
    pub description: &'a str,
}

/// Render slash command autocomplete menu card matching `chrome.render_slash_menu`.
pub fn render_slash_menu(
    commands: &[SlashMenuEntry<'_>],
    selected_index: usize,
    max_rows: usize,
    width: usize,
) -> Vec<String> {
    if commands.is_empty() || max_rows == 0 {
        return Vec::new();
    }
    let width = width.max(8);
    let selected = selected_index.min(commands.len() - 1);

    if max_rows >= 4 && width >= 24 {
        let limit = max_rows.saturating_sub(2).max(1);
        let start = selected
            .saturating_sub(limit / 2)
            .min(commands.len().saturating_sub(limit));
        let end = (start + limit).min(commands.len());
        let visible = &commands[start..end];
        let content_w = width.saturating_sub(4).max(4);
        let max_usage = visible
            .iter()
            .map(|c| string_display_width(c.usage))
            .max()
            .unwrap_or(8)
            .clamp(6, (content_w / 2).max(6))
            .min(22);

        let mut body_rows = Vec::with_capacity(visible.len());
        for (offset, cmd) in visible.iter().enumerate() {
            let idx = start + offset;
            let usage_padded = pad_plain(&truncate_plain(cmd.usage, max_usage), max_usage);
            let desc_budget = content_w.saturating_sub(max_usage + 4);
            let desc_str = if desc_budget >= 4 {
                truncate_plain(cmd.description, desc_budget)
            } else {
                String::new()
            };
            if idx == selected {
                let mut row = format!(
                    "{ACCENT}{BOLD}{ICON_ARROW}{RESET} {BRIGHT_WHITE}{BOLD}{usage_padded}{RESET}"
                );
                if !desc_str.is_empty() {
                    row.push_str(&format!("  {TEXT}{desc_str}{RESET}"));
                }
                body_rows.push(paint_row(
                    &truncate_plain(&row, content_w),
                    content_w,
                    HIGHLIGHT_BG,
                ));
            } else {
                let mut row = format!("  {TEXT}{usage_padded}{RESET}");
                if !desc_str.is_empty() {
                    row.push_str(&format!("  {SUBTLE}{desc_str}{RESET}"));
                }
                body_rows.push(row);
            }
        }
        let boxed = render_box(
            &body_rows,
            width,
            &format!("{ACCENT}{BOLD}/ commands{RESET}"),
            &format!("{SUBTLE}{}/{}{RESET}", selected + 1, commands.len()),
            &format!("{SUBTLE}↑/↓ 选择 · Tab/Enter 确认 · Esc 关闭{RESET}"),
            BORDER,
        );
        return boxed
            .into_iter()
            .take(max_rows)
            .map(|r| truncate_plain(&r, width))
            .collect();
    }

    let limit = if max_rows >= 2 { max_rows - 1 } else { 1 };
    let start = selected
        .saturating_sub(limit / 2)
        .min(commands.len().saturating_sub(limit));
    let mut rows = Vec::new();
    for (idx, cmd) in commands
        .iter()
        .enumerate()
        .take((start + limit).min(commands.len()))
        .skip(start)
    {
        let marker = if idx == selected { ICON_ARROW } else { " " };
        let label = truncate_plain(
            &format!(" {marker} {}  {}", cmd.usage, cmd.description),
            width,
        );
        if idx == selected {
            rows.push(paint_row(
                &format!("{ACCENT}{BOLD}{label}{RESET}"),
                width,
                HIGHLIGHT_BG,
            ));
        } else {
            rows.push(format!("{SUBTLE}{label}{RESET}"));
        }
    }
    if max_rows >= 2 {
        rows.push(format!(
            " {SUBTLE}{}/{} · ↑/↓{RESET}",
            selected + 1,
            commands.len()
        ));
    }
    rows.into_iter().take(max_rows).collect()
}

/// Differential ANSI frame renderer with synchronized update framing (`DEC 2026`).
#[derive(Default)]
pub struct FrameRenderer {
    prev_lines: Vec<String>,
    prev_size: (usize, usize),
}

impl FrameRenderer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn invalidate(&mut self) {
        self.prev_lines.clear();
        self.prev_size = (0, 0);
    }

    pub fn draw(&mut self, lines: &[String], cols: usize, rows: usize) -> io::Result<()> {
        let size_changed = self.prev_size != (cols, rows);
        if size_changed {
            self.prev_lines.clear();
            self.prev_size = (cols, rows);
        }

        let max_col = cols.saturating_sub(1).max(1);
        let mut updates = String::new();
        let mut next_prev = Vec::with_capacity(rows);
        for row_idx in 0..rows {
            let line = lines
                .get(row_idx)
                .map(|l| truncate_plain(l, max_col))
                .unwrap_or_default();
            let changed = size_changed
                || self.prev_lines.get(row_idx).map(String::as_str) != Some(line.as_str());
            if changed {
                updates.push_str(&format!(
                    "\x1b[{};1H\x1b[0m{}\x1b[0m\x1b[K",
                    row_idx + 1,
                    line
                ));
            }
            next_prev.push(line);
        }
        self.prev_lines = next_prev;

        if updates.is_empty() {
            return Ok(());
        }

        // Wrap changed rows in DEC-2026 synchronized update without full-screen clear (\x1b[2J)
        // so terminals paint atomically with zero black-flash flicker.
        let mut out = String::with_capacity(updates.len() + 32);
        out.push_str("\x1b[?2026h");
        out.push_str(&updates);
        out.push_str("\x1b[?2026l");

        let mut stdout = io::stdout().lock();
        stdout.write_all(out.as_bytes())?;
        stdout.flush()
    }
}
