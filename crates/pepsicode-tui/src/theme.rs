//! Exact 1:1 terminal palette matching `pepsicode/tui/theme.py`.

pub const RESET: &str = "\x1b[0m";
pub const BOLD: &str = "\x1b[1m";
pub const DIM: &str = "\x1b[2m";
pub const ITALIC: &str = "\x1b[3m";
pub const UNDERLINE: &str = "\x1b[4m";
pub const REVERSE: &str = "\x1b[7m";

pub const RED: &str = "\x1b[31m";
pub const GREEN: &str = "\x1b[32m";
pub const YELLOW: &str = "\x1b[33m";
pub const BLUE: &str = "\x1b[34m";
pub const MAGENTA: &str = "\x1b[35m";
pub const CYAN: &str = "\x1b[36m";

pub const BRIGHT_RED: &str = "\x1b[91m";
pub const BRIGHT_GREEN: &str = "\x1b[92m";
pub const BRIGHT_YELLOW: &str = "\x1b[93m";
pub const BRIGHT_BLUE: &str = "\x1b[94m";
pub const BRIGHT_MAGENTA: &str = "\x1b[95m";
pub const BRIGHT_CYAN: &str = "\x1b[96m";
pub const BRIGHT_WHITE: &str = "\x1b[97m";

pub const BRAND_LIME: &str = "\x1b[38;5;155m";
pub const BRAND_LIME_DIM: &str = "\x1b[38;5;113m";
pub const ACCENT: &str = BRAND_LIME;
pub const PLAN_ACCENT: &str = "\x1b[38;5;81m";
pub const PLAN_BADGE_BG: &str = "\x1b[48;5;23m";
pub const BUILD_BADGE_BG: &str = "\x1b[48;5;22m";
pub const WARN_BADGE_BG: &str = "\x1b[48;5;58m";
pub const TEXT: &str = "\x1b[38;5;252m";
pub const TEXT_FAINT: &str = "\x1b[38;5;240m";
pub const BORDER: &str = "\x1b[38;5;239m";
pub const BORDER_ACTIVE: &str = BRAND_LIME;
pub const BORDER_DIM: &str = "\x1b[38;5;236m";
pub const SUBTLE: &str = "\x1b[38;5;245m";
pub const SURFACE_BG: &str = "\x1b[48;5;235m";
pub const HIGHLIGHT_BG: &str = "\x1b[48;5;238m";
pub const PROGRESS_TRACK_BG: &str = "\x1b[48;5;237m";
pub const CODE_BG: &str = "\x1b[48;5;235m";
pub const USER_BG: &str = "\x1b[48;5;236m";
pub const DIFF_ADD_BG: &str = "\x1b[48;5;22m";
pub const DIFF_DEL_BG: &str = "\x1b[48;5;52m";
pub const CODE_FG: &str = "\x1b[38;5;117m";
pub const QUOTE_BAR: &str = BRAND_LIME_DIM;
pub const HEADING_ACCENT: &str = BRAND_LIME;

pub const ICON_PROMPT: &str = ">";
pub const ICON_DOT: &str = "·";
pub const ICON_ARROW: &str = ">";
pub const ICON_DIVIDER: &str = "-";

/// Exact dual-tone PepsiCode ASCII hero wordmark from `stream_renderer.py`.
pub const HOME_WORDMARK: [(&str, &str); 3] = [
    ("█▀▀█ █▀▀ █▀▀█ █▀▀ ▀█▀", "█▀▀ █▀▀█ █▀▀▄ █▀▀"),
    ("█▄▄█ █▀▀ █▄▄█ ▀▀█  █ ", "█   █  █ █  █ █▀▀"),
    ("▀    ▀▀▀ ▀    ▀▀▀ ▀▀▀", "▀▀▀ ▀▀▀▀ ▀▀▀  ▀▀▀"),
];
