//! CJK-safe multi-line prompt input editor with reverse-video block cursor.
//!
//! 1:1 port of `pepsicode/tui/input.py`. Cursor offset is in Unicode scalar indices (`char`).

use crate::text_layout::{char_display_width, string_display_width, truncate_plain};
use crate::theme::{ACCENT, BOLD, DIM, ICON_PROMPT, RESET, REVERSE};

#[derive(Debug, Clone)]
pub struct VisualRow {
    pub start_char: usize,
    pub end_char: usize,
    pub cells: Vec<(usize, char, usize)>,
    pub newline_char: Option<usize>,
}

/// Convert a char index into a byte index within `s`.
pub fn char_to_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

pub fn render_input_prompt(
    current_input: &str,
    cursor_char: usize,
    width: usize,
    hint: &str,
) -> String {
    let prompt_icon = format!("{ACCENT}{BOLD}{ICON_PROMPT}{RESET}");
    if current_input.is_empty() {
        let clipped = truncate_plain(hint, width.saturating_sub(3));
        let mut chars = clipped.chars();
        if let Some(first) = chars.next() {
            let rest: String = chars.collect();
            return format!(" {prompt_icon} {REVERSE}{first}{RESET}{DIM}{rest}{RESET}");
        }
        return format!(" {prompt_icon} {REVERSE} {RESET}");
    }

    let chars: Vec<char> = current_input
        .chars()
        .map(|c| match c {
            '\n' | '\r' => '↵',
            '\t' => ' ',
            other => other,
        })
        .collect();
    let offset = cursor_char.min(chars.len());
    let current = chars.get(offset).copied().unwrap_or(' ');
    let before_slice = &chars[..offset];
    let after_slice = if offset < chars.len() {
        &chars[offset + 1..]
    } else {
        &[]
    };

    let available = width.saturating_sub(3).max(2);
    let total_w: usize = chars.iter().copied().map(char_display_width).sum::<usize>()
        + usize::from(offset == chars.len());
    if total_w <= available {
        let before: String = before_slice.iter().collect();
        let after: String = after_slice.iter().collect();
        return format!(" {prompt_icon} {before}{REVERSE}{BOLD}{current}{RESET}{after}");
    }

    let cur_w = char_display_width(current);
    let left_budget = available.saturating_sub(cur_w + 2);
    let mut start = offset;
    let mut used = 0usize;
    while start > 0 {
        let w = char_display_width(chars[start - 1]);
        if used + w > left_budget {
            break;
        }
        start -= 1;
        used += w;
    }
    let mut before = String::new();
    if start > 0 {
        before.push('‹');
    }
    for &c in &chars[start..offset] {
        before.push(c);
    }

    let rem = available.saturating_sub(string_display_width(&before) + cur_w);
    let mut after = String::new();
    let mut used_tail = 0usize;
    let mut taken = 0usize;
    for &c in after_slice {
        let w = char_display_width(c);
        if used_tail + w > rem.saturating_sub(1) {
            break;
        }
        after.push(c);
        used_tail += w;
        taken += 1;
    }
    if taken < after_slice.len() && rem > 0 {
        after.push('›');
    }
    format!(" {prompt_icon} {before}{REVERSE}{BOLD}{current}{RESET}{after}")
}

pub fn layout_input_lines(current_input: &str, content_width: usize) -> Vec<VisualRow> {
    let content_width = content_width.max(2);
    let chars: Vec<char> = current_input.chars().collect();
    let mut rows = Vec::new();
    let mut row_start = 0usize;
    let mut cells: Vec<(usize, char, usize)> = Vec::new();
    let mut col = 0usize;
    let mut i = 0usize;

    while i < chars.len() {
        let ch = chars[i];
        if ch == '\n' || ch == '\r' {
            rows.push(VisualRow {
                start_char: row_start,
                end_char: i,
                cells: std::mem::take(&mut cells),
                newline_char: Some(i),
            });
            if ch == '\r' && chars.get(i + 1) == Some(&'\n') {
                i += 2;
            } else {
                i += 1;
            }
            row_start = i;
            col = 0;
            continue;
        }
        let disp = if ch == '\t' { ' ' } else { ch };
        let cw = char_display_width(disp);
        if cw > 0 && col + cw > content_width && !cells.is_empty() {
            rows.push(VisualRow {
                start_char: row_start,
                end_char: i,
                cells: std::mem::take(&mut cells),
                newline_char: None,
            });
            row_start = i;
            col = 0;
        }
        cells.push((i, disp, cw));
        col += cw;
        i += 1;
    }

    rows.push(VisualRow {
        start_char: row_start,
        end_char: chars.len(),
        cells,
        newline_char: None,
    });
    rows
}

fn locate_cursor(rows: &[VisualRow], cursor: usize, content_width: usize) -> (usize, usize, bool) {
    for (row_idx, row) in rows.iter().enumerate() {
        let mut col = 0usize;
        for &(c_off, _, cw) in &row.cells {
            if c_off == cursor {
                return (row_idx, col, false);
            }
            col += cw;
        }
        let is_eol = row
            .newline_char
            .is_some_and(|nl| cursor >= row.end_char && cursor <= nl)
            || (row_idx + 1 == rows.len() && cursor >= row.end_char);
        if is_eol {
            if col + 1 > content_width {
                return (row_idx + 1, 0, true);
            }
            return (row_idx, col, false);
        }
    }
    (rows.len().saturating_sub(1), 0, false)
}

/// Render an auto-wrapping multi-line composer prompt.
/// Returns `(visible_lines, next_scroll_row, cursor_row, total_rows)`.
pub fn render_multiline_input(
    current_input: &str,
    cursor_char: usize,
    width: usize,
    max_lines: usize,
    scroll_row: usize,
    hint: &str,
) -> (Vec<String>, usize, usize, usize) {
    let max_lines = max_lines.max(1);
    if max_lines <= 1 || width < 8 || current_input.is_empty() {
        return (
            vec![render_input_prompt(current_input, cursor_char, width, hint)],
            0,
            0,
            1,
        );
    }

    let total_chars = current_input.chars().count();
    let offset = cursor_char.min(total_chars);
    let content_width = width.saturating_sub(3).max(2);
    let rows = layout_input_lines(current_input, content_width);
    let (cursor_row, _, needs_extra) = locate_cursor(&rows, offset, content_width);

    let prompt_icon = format!("{ACCENT}{BOLD}{ICON_PROMPT}{RESET}");
    let mut rendered = Vec::with_capacity(rows.len() + 1);
    for (row_idx, row) in rows.iter().enumerate() {
        let prefix = if row_idx == 0 {
            format!(" {prompt_icon} ")
        } else {
            "   ".to_string()
        };
        let mut line = prefix;
        let mut cursor_placed = false;
        for &(c_off, disp, _) in &row.cells {
            if c_off == offset {
                line.push_str(&format!("{REVERSE}{BOLD}{disp}{RESET}"));
                cursor_placed = true;
            } else {
                line.push(disp);
            }
        }
        let is_eol = !cursor_placed
            && (row
                .newline_char
                .is_some_and(|nl| offset >= row.end_char && offset <= nl)
                || (row_idx + 1 == rows.len() && offset >= row.end_char));
        if is_eol && !needs_extra {
            line.push_str(&format!("{REVERSE}{BOLD} {RESET}"));
        }
        rendered.push(line);
        if is_eol && needs_extra {
            rendered.push(format!("   {REVERSE}{BOLD} {RESET}"));
        }
    }

    let total_rows = rendered.len();
    let max_scroll = total_rows.saturating_sub(max_lines);
    let mut next_scroll = scroll_row.min(max_scroll);
    if cursor_row < next_scroll {
        next_scroll = cursor_row;
    } else if cursor_row >= next_scroll + max_lines {
        next_scroll = cursor_row + 1 - max_lines;
    }
    next_scroll = next_scroll.min(max_scroll);
    let visible = rendered[next_scroll..(next_scroll + max_lines).min(total_rows)].to_vec();
    (visible, next_scroll, cursor_row, total_rows)
}

pub fn move_cursor_vertical(
    current_input: &str,
    cursor_char: usize,
    width: usize,
    direction: isize,
) -> Option<usize> {
    if current_input.is_empty() || (direction != -1 && direction != 1) {
        return None;
    }
    let content_width = width.saturating_sub(3).max(2);
    let rows = layout_input_lines(current_input, content_width);
    let offset = cursor_char.min(current_input.chars().count());
    let (mut cur_row, mut cur_col, needs_extra) = locate_cursor(&rows, offset, content_width);
    if needs_extra {
        cur_row = cur_row.saturating_sub(1);
        cur_col = content_width;
    }
    let target_idx = cur_row as isize + direction;
    if target_idx < 0 || target_idx as usize >= rows.len() {
        return None;
    }
    let target = &rows[target_idx as usize];
    if target.cells.is_empty() {
        return Some(target.start_char);
    }
    let mut col = 0usize;
    let mut best = target.end_char;
    let mut best_dist = usize::MAX;
    for &(c_off, _, cw) in &target.cells {
        let dist = col.abs_diff(cur_col);
        if dist < best_dist {
            best_dist = dist;
            best = c_off;
        }
        col += cw;
    }
    if col.abs_diff(cur_col) < best_dist {
        best = target.end_char;
    }
    Some(best)
}
