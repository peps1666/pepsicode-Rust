//! Rich terminal Markdown renderer matching `pepsicode/tui/markdown.py`.
//!
//! Renders headings (`BRAND_LIME`), inline code (`GREEN` for paths, `CODE_FG` for code),
//! bold/italic, fenced code blocks with `CODE_BG` & language header, blockquotes,
//! lists, and width-adaptive Markdown tables.

use std::sync::OnceLock;

use regex::Regex;

use crate::text_layout::{paint_row, string_display_width, wrap_text};
use crate::theme::{
    BOLD, BORDER, BORDER_DIM, BRAND_LIME_DIM, BRIGHT_WHITE, CODE_BG, CODE_FG, CYAN, GREEN,
    HEADING_ACCENT, ITALIC, QUOTE_BAR, RESET, SUBTLE, TEXT,
};

fn inline_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"`([^`]+)`|\*\*([^*]+)\*\*|\*([^*\s][^*]*)\*").expect("valid markdown regex")
    })
}

fn filename_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[^\s/\\]+\.[A-Za-z0-9_-]{1,16}$").expect("valid regex"))
}

fn table_sep_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^:?-+:?$").expect("valid regex"))
}

fn render_inline(text: &str, resume: &str) -> String {
    inline_regex()
        .replace_all(text, |caps: &regex::Captures<'_>| {
            let chunk = if let Some(code) = caps.get(1) {
                let val = code.as_str();
                let is_path =
                    val.contains('/') || val.contains('\\') || filename_regex().is_match(val);
                let color = if is_path { GREEN } else { CODE_FG };
                format!("{color}{val}{RESET}")
            } else if let Some(bold) = caps.get(2) {
                format!("{BOLD}{}{RESET}", bold.as_str())
            } else if let Some(italic) = caps.get(3) {
                format!("{ITALIC}{}{RESET}", italic.as_str())
            } else {
                caps[0].to_string()
            };
            if resume.is_empty() {
                chunk
            } else {
                format!("{chunk}{resume}")
            }
        })
        .into_owned()
}

fn split_table_cells(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim();
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut escaped = false;
    let mut in_code = false;
    let mut seps = 0usize;

    for ch in trimmed.chars() {
        if escaped {
            if ch != '|' {
                cur.push('\\');
            }
            cur.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '`' {
            in_code = !in_code;
            cur.push(ch);
        } else if ch == '|' && !in_code {
            cells.push(cur.trim().to_string());
            cur.clear();
            seps += 1;
        } else {
            cur.push(ch);
        }
    }
    if escaped {
        cur.push('\\');
    }
    cells.push(cur.trim().to_string());
    if seps == 0 {
        return None;
    }
    if trimmed.starts_with('|') && !cells.is_empty() {
        cells.remove(0);
    }
    if trimmed.ends_with('|') && !trimmed.ends_with("\\|") && !cells.is_empty() {
        cells.pop();
    }
    Some(cells)
}

fn is_table_separator(cells: Option<&[String]>, expected_cols: usize) -> bool {
    let Some(c) = cells else {
        return false;
    };
    c.len() == expected_cols && c.iter().all(|cell| table_sep_regex().is_match(cell))
}

fn render_table(header: &[String], rows: &[Vec<String>], width: usize) -> Vec<String> {
    let hdr_style = format!("{BRIGHT_WHITE}{BOLD}");
    let styled_header: Vec<String> = header
        .iter()
        .map(|c| format!("{hdr_style}{}{RESET}", render_inline(c, &hdr_style)))
        .collect();
    let styled_rows: Vec<Vec<String>> = rows
        .iter()
        .map(|r| r.iter().map(|c| render_inline(c, "")).collect())
        .collect();

    let col_count = header
        .len()
        .max(styled_rows.iter().map(Vec::len).max().unwrap_or(0));
    let mut col_widths = vec![0usize; col_count];
    for (i, cell) in styled_header.iter().enumerate() {
        col_widths[i] = col_widths[i].max(string_display_width(cell));
    }
    for row in &styled_rows {
        for (i, cell) in row.iter().enumerate() {
            col_widths[i] = col_widths[i].max(string_display_width(cell));
        }
    }
    let total_w: usize = col_widths.iter().sum::<usize>() + 3 * col_count.saturating_sub(1);

    if total_w <= width {
        let mut out = Vec::new();
        let format_row = |cells: &[String]| -> String {
            let mut parts = Vec::with_capacity(col_count);
            for (i, &cw) in col_widths.iter().enumerate().take(col_count) {
                let cell = cells.get(i).map(String::as_str).unwrap_or("");
                let w = string_display_width(cell);
                if i + 1 < col_count && w < cw {
                    parts.push(format!("{cell}{}", " ".repeat(cw - w)));
                } else {
                    parts.push(cell.to_string());
                }
            }
            parts.join(&format!(" {BORDER}│{RESET} "))
        };
        out.push(format_row(&styled_header));
        let sep_segs: Vec<String> = col_widths
            .iter()
            .enumerate()
            .map(|(i, &cw)| {
                let extra = if i == 0 || i + 1 == col_count { 1 } else { 2 };
                "─".repeat(cw.max(1) + extra)
            })
            .collect();
        out.push(format!("{BORDER}{}{RESET}", sep_segs.join("┼")));
        for row in &styled_rows {
            out.push(format_row(row));
        }
        return out;
    }

    // Narrow viewport fallback: labeled fields
    let mut out = Vec::new();
    for (r_idx, row) in styled_rows.iter().enumerate() {
        if r_idx > 0 {
            out.push(String::new());
        }
        for (i, val) in row.iter().enumerate() {
            if let Some(label) = header.get(i) {
                out.push(format!(
                    "{BOLD}{}{RESET}: {val}",
                    render_inline(label, BOLD)
                ));
            } else {
                out.push(val.clone());
            }
        }
    }
    out
}

/// Render Markdown text into terminal-styled ANSI lines fitted to `width`.
pub fn render_markdownish(content: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let raw_lines: Vec<&str> = content.split('\n').collect();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < raw_lines.len() {
        let line = raw_lines[i];
        let trimmed = line.trim_start();

        // Fenced code block
        if let Some(rest) = trimmed.strip_prefix("```") {
            let lang = rest.trim();
            let header = if lang.is_empty() {
                format!("{BORDER_DIM}{}{RESET}", "─".repeat(width.min(48)))
            } else {
                let bar_len = width.saturating_sub(string_display_width(lang) + 5).min(40);
                format!(
                    "{BORDER_DIM}── {RESET}{CYAN}{lang}{RESET} {BORDER_DIM}{}{RESET}",
                    "─".repeat(bar_len)
                )
            };
            out.push(header);
            i += 1;
            while i < raw_lines.len() {
                if raw_lines[i].trim_start().starts_with("```") {
                    i += 1;
                    break;
                }
                let code_line = raw_lines[i].replace('\t', "    ");
                for part in wrap_text(&code_line, width.saturating_sub(2).max(4)) {
                    out.push(paint_row(
                        &format!(" {CODE_FG}{part}{RESET}"),
                        width,
                        CODE_BG,
                    ));
                }
                i += 1;
            }
            out.push(format!("{BORDER_DIM}{}{RESET}", "─".repeat(width.min(48))));
            continue;
        }

        // Markdown table
        if let Some(header_cells) = split_table_cells(line)
            && i + 1 < raw_lines.len()
            && is_table_separator(
                split_table_cells(raw_lines[i + 1]).as_deref(),
                header_cells.len(),
            )
        {
            i += 2;
            let mut body_rows = Vec::new();
            while i < raw_lines.len() {
                if let Some(cells) = split_table_cells(raw_lines[i]) {
                    body_rows.push(cells);
                    i += 1;
                } else {
                    break;
                }
            }
            out.extend(render_table(&header_cells, &body_rows, width));
            continue;
        }

        // Horizontal rule
        if matches!(trimmed, "---" | "***" | "___") {
            out.push(format!("{BORDER_DIM}{}{RESET}", "─".repeat(width.min(48))));
            i += 1;
            continue;
        }

        // Headings
        if let Some(h) = trimmed.strip_prefix("### ") {
            let styled = format!(
                "{HEADING_ACCENT}{BOLD}{}{RESET}",
                render_inline(h, HEADING_ACCENT)
            );
            out.extend(wrap_text(&styled, width));
            i += 1;
            continue;
        }
        if let Some(h) = trimmed.strip_prefix("## ") {
            let styled = format!(
                "{HEADING_ACCENT}{BOLD}{}{RESET}",
                render_inline(h, HEADING_ACCENT)
            );
            out.extend(wrap_text(&styled, width));
            i += 1;
            continue;
        }
        if let Some(h) = trimmed.strip_prefix("# ") {
            let styled = format!(
                "{BRIGHT_WHITE}{BOLD}{}{RESET}",
                render_inline(h, &format!("{BRIGHT_WHITE}{BOLD}"))
            );
            out.extend(wrap_text(&styled, width));
            i += 1;
            continue;
        }

        // Blockquote
        if let Some(q) = trimmed.strip_prefix("> ") {
            let styled = render_inline(q, SUBTLE);
            for part in wrap_text(
                &format!("{SUBTLE}{styled}{RESET}"),
                width.saturating_sub(3).max(4),
            ) {
                out.push(format!("{QUOTE_BAR}▎{RESET} {part}"));
            }
            i += 1;
            continue;
        }

        // Bullet list
        if let Some(rest) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            let indent = line.len() - trimmed.len();
            let pad = " ".repeat(indent);
            let styled = render_inline(rest, TEXT);
            let wrapped = wrap_text(
                &format!("{TEXT}{styled}{RESET}"),
                width.saturating_sub(indent + 2).max(4),
            );
            for (idx, part) in wrapped.into_iter().enumerate() {
                if idx == 0 {
                    out.push(format!("{pad}{BRAND_LIME_DIM}•{RESET} {part}"));
                } else {
                    out.push(format!("{pad}  {part}"));
                }
            }
            i += 1;
            continue;
        }

        if trimmed.is_empty() {
            out.push(String::new());
            i += 1;
            continue;
        }

        let styled = format!("{TEXT}{}{RESET}", render_inline(line, TEXT));
        out.extend(wrap_text(&styled, width));
        i += 1;
    }

    if out.is_empty() {
        out.push(String::new());
    }
    out
}
