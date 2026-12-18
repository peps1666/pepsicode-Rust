//! Native Rust TUI — 1:1 visual & functional port of `pepsicode/tui/`.

pub mod app;
pub mod chrome;
pub mod commands;
pub mod diff_render;
pub mod idle_sharks;
pub mod input;
pub mod markdown;
pub mod modals;
pub mod text_layout;
pub mod theme;
pub mod transcript;

pub use app::{TuiError, run_tui};
