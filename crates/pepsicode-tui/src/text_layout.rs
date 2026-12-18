//! ANSI-aware and CJK-display-width-safe text measurement, truncation, padding, and wrapping.
//!
//! 1:1 port of `pepsicode/tui/text_layout.py`.

use unicode_width::UnicodeWidthChar;

use crate::theme::{RESET, SUBTLE};

/// Compute terminal column width of a single Unicode scalar value.
pub fn char_display_width(ch: char) -> usize {
    if ch == '\t' {
        return 4;
    }
    ch.width().unwrap_or(0)
}

/// Remove ANSI CSI escape sequences (`\x1b[...m` etc.) from `text`.
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Terminal display width of `text`, ignoring ANSI escape sequences.
pub fn string_display_width(text: &str) -> usize {
    let mut width = 0usize;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
            continue;
        }
        width += char_display_width(c);
    }
    width
}

/// Truncate an ANSI-styled string to fit within `max_width` display columns,
/// appending `…` if truncated and closing any open SGR styles cleanly.
pub fn truncate_plain(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if string_display_width(text) <= max_width {
        return text.to_string();
    }
    let limit = max_width.saturating_sub(1);
    let mut out = String::with_capacity(text.len());
    let mut used = 0usize;
    let mut has_ansi = false;
    let mut chars = text.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            has_ansi = true;
            out.push(c);
            out.push(chars.next().unwrap());
            for next in chars.by_ref() {
                out.push(next);
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
            continue;
        }
        let cw = char_display_width(c);
        if used + cw > limit {
            break;
        }
        out.push(c);
        used += cw;
    }
    if max_width >= 1 {
        out.push('…');
    }
    if has_ansi {
        out.push_str(RESET);
    }
    out
}

/// Pad `text` on the right with spaces to reach `width` display columns.
pub fn pad_plain(text: &str, width: usize) -> String {
    let w = string_display_width(text);
    if w >= width {
        text.to_string()
    } else {
        let mut s = String::with_capacity(text.len() + (width - w));
        s.push_str(text);
        for _ in 0..(width - w) {
            s.push(' ');
        }
        s
    }
}

/// Paint an ANSI-styled line with a uniform background fill across `width` columns.
pub fn paint_row(text: &str, width: usize, bg: &str) -> String {
    if bg.is_empty() {
        return pad_plain(&truncate_plain(text, width), width);
    }
    let clipped = truncate_plain(text, width);
    let padded = pad_plain(&clipped, width);
    let with_bg = padded.replace(RESET, &format!("{RESET}{bg}"));
    format!("{bg}{with_bg}{RESET}")
}

/// Wrap an ANSI-styled string into lines of at most `width` display columns,
/// preserving active SGR sequences across wrapped lines.
pub fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut result = Vec::new();
    for raw_line in text.split('\n') {
        if raw_line.is_empty() {
            result.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut active_sgr = String::new();
        let mut col = 0usize;
        let mut chars = raw_line.chars().peekable();

        while let Some(c) = chars.next() {
            if c == '\x1b' && chars.peek() == Some(&'[') {
                let mut seq = String::from("\x1b[");
                chars.next();
                for next in chars.by_ref() {
                    seq.push(next);
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
                if seq == RESET {
                    active_sgr.clear();
                } else {
                    active_sgr.push_str(&seq);
                }
                current.push_str(&seq);
                continue;
            }
            let disp_str;
            let cw = if c == '\t' {
                disp_str = "    ";
                4
            } else {
                disp_str = "";
                char_display_width(c)
            };
            if cw > 0 && col + cw > width && col > 0 {
                if !active_sgr.is_empty() {
                    current.push_str(RESET);
                }
                result.push(current);
                current = active_sgr.clone();
                col = 0;
            }
            if disp_str.is_empty() {
                current.push(c);
            } else {
                current.push_str(disp_str);
            }
            col += cw;
        }
        if !active_sgr.is_empty() && !current.ends_with(RESET) {
            current.push_str(RESET);
        }
        result.push(current);
    }
    if result.is_empty() {
        result.push(String::new());
    }
    result
}

/// Truncate a filesystem path in the middle so both prefix and leaf filename remain visible.
pub fn truncate_path_middle(raw_path: &str, max_width: usize) -> String {
    if string_display_width(raw_path) <= max_width {
        return raw_path.to_string();
    }
    if max_width <= 3 {
        return truncate_plain(raw_path, max_width);
    }
    let sep_idx = raw_path.rfind(['/', '\\']);
    let Some(sep) = sep_idx else {
        return truncate_plain(raw_path, max_width);
    };
    let leaf = &raw_path[sep..];
    let leaf_w = string_display_width(leaf);
    if leaf_w + 2 >= max_width {
        return truncate_plain(&raw_path[sep + 1..], max_width);
    }
    let prefix_budget = max_width - leaf_w - 1;
    let mut prefix = String::new();
    let mut used = 0usize;
    for c in raw_path[..sep].chars() {
        let cw = char_display_width(c);
        if used + cw > prefix_budget {
            break;
        }
        prefix.push(c);
        used += cw;
    }
    format!("{prefix}…{leaf}")
}

/// Style a path with subtle parent directory and highlighted leaf name.
pub fn style_path(raw_path: &str, max_width: usize, leaf_color: &str) -> String {
    let display = truncate_path_middle(raw_path, max_width.max(1));
    if let Some(sep) = display.rfind(['/', '\\'])
        && sep + 1 < display.len()
    {
        let parent = &display[..=sep];
        let leaf = &display[sep + 1..];
        return format!("{SUBTLE}{parent}{RESET}{leaf_color}{leaf}{RESET}");
    }
    format!("{leaf_color}{display}{RESET}")
}
