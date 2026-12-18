//! Terminal unified diff coloring and word-level emphasis.
//!
//! 1:1 port of `pepsicode/tui/diff_render.py`.

use crate::theme::{
    BOLD, BRIGHT_RED, CYAN, DIFF_ADD_BG, DIFF_DEL_BG, DIM, GREEN, RED, RESET, REVERSE, SUBTLE,
};

pub type CharRange = Option<(usize, usize)>;

pub fn compute_changed_ranges(removed: &str, added: &str) -> (CharRange, CharRange) {
    if removed.is_empty() || added.is_empty() {
        return (None, None);
    }
    let rem_chars: Vec<char> = removed.chars().collect();
    let add_chars: Vec<char> = added.chars().collect();
    let mut p = 0usize;
    while p < rem_chars.len() && p < add_chars.len() && rem_chars[p] == add_chars[p] {
        p += 1;
    }
    let mut s = 0usize;
    while s < (rem_chars.len() - p)
        && s < (add_chars.len() - p)
        && rem_chars[rem_chars.len() - 1 - s] == add_chars[add_chars.len() - 1 - s]
    {
        s += 1;
    }
    let rem_end = rem_chars.len() - s;
    let add_end = add_chars.len() - s;
    (
        (p < rem_end).then_some((p, rem_end)),
        (p < add_end).then_some((p, add_end)),
    )
}

fn apply_word_emphasis(
    content: &str,
    color: &str,
    range: Option<(usize, usize)>,
    bg: &str,
) -> String {
    let Some((start, end)) = range else {
        return format!("{bg}{color}{content}{RESET}");
    };
    let chars: Vec<char> = content.chars().collect();
    let pre: String = chars[..start].iter().collect();
    let mid: String = chars[start..end].iter().collect();
    let post: String = chars[end..].iter().collect();
    format!("{bg}{color}{pre}{BOLD}{REVERSE}{mid}{RESET}{bg}{color}{post}{RESET}")
}

fn style_diff_inner(
    lines: &[String],
    inline_bg: bool,
) -> (Vec<String>, Vec<(String, &'static str)>) {
    let mut painted = Vec::new();
    let mut styled = Vec::new();
    let rem_prefix = format!("{}{RED}", if inline_bg { DIFF_DEL_BG } else { "" });
    let add_prefix = format!("{}{GREEN}", if inline_bg { DIFF_ADD_BG } else { "" });
    let paired_rem = format!("{rem_prefix}-{RESET}");
    let paired_add = format!("{add_prefix}+{RESET}");

    let mut i = 0usize;
    while i < lines.len() {
        let line = &lines[i];
        if line.starts_with("--- ") || line.starts_with("+++ ") || line.starts_with("@@ ") {
            let row = format!("{CYAN}{line}{RESET}");
            if inline_bg {
                painted.push(row);
            } else {
                styled.push((row, ""));
            }
            i += 1;
            continue;
        }
        if line.starts_with('-') {
            let mut removals = Vec::new();
            let mut additions = Vec::new();
            while i < lines.len() {
                let change = &lines[i];
                if !change.starts_with('-') || (!inline_bg && change.starts_with("--- ")) {
                    break;
                }
                removals.push(&change[1..]);
                i += 1;
            }
            while i < lines.len() {
                let change = &lines[i];
                if !change.starts_with('+') || (!inline_bg && change.starts_with("+++ ")) {
                    break;
                }
                additions.push(&change[1..]);
                i += 1;
            }
            let paired = removals.len().min(additions.len());
            for idx in 0..paired {
                let (rr, ar) = compute_changed_ranges(removals[idx], additions[idx]);
                let r_row = format!(
                    "{paired_rem}{}",
                    apply_word_emphasis(removals[idx], RED, rr, DIFF_DEL_BG)
                );
                let a_row = format!(
                    "{paired_add}{}",
                    apply_word_emphasis(additions[idx], GREEN, ar, DIFF_ADD_BG)
                );
                if inline_bg {
                    painted.push(r_row);
                    painted.push(a_row);
                } else {
                    styled.push((r_row, DIFF_DEL_BG));
                    styled.push((a_row, DIFF_ADD_BG));
                }
            }
            for rem in &removals[paired..] {
                let row = format!("{rem_prefix}-{rem}{RESET}");
                if inline_bg {
                    painted.push(row);
                } else {
                    styled.push((row, DIFF_DEL_BG));
                }
            }
            for add in &additions[paired..] {
                let row = format!("{add_prefix}+{add}{RESET}");
                if inline_bg {
                    painted.push(row);
                } else {
                    styled.push((row, DIFF_ADD_BG));
                }
            }
            continue;
        }
        if line.starts_with('+') {
            let row = format!("{add_prefix}{line}{RESET}");
            if inline_bg {
                painted.push(row);
            } else {
                styled.push((row, DIFF_ADD_BG));
            }
        } else if inline_bg {
            painted.push(format!("{DIM}{line}{RESET}"));
        } else {
            let color = if line.trim_start().starts_with("ERROR:")
                || line.trim_start().starts_with("Error:")
                || line.trim_start().starts_with("error:")
            {
                BRIGHT_RED
            } else {
                SUBTLE
            };
            styled.push((format!("{color}{line}{RESET}"), ""));
        }
        i += 1;
    }
    (painted, styled)
}

pub fn style_diff_lines(lines: &[String]) -> Vec<(String, &'static str)> {
    style_diff_inner(lines, false).1
}

pub fn colorize_unified_diff_block(block: &str) -> Vec<String> {
    let lines: Vec<String> = block.lines().map(ToString::to_string).collect();
    style_diff_inner(&lines, true).0
}
