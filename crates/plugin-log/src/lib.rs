//! Log viewing for the desk shell.
//!
//! A log can be far larger than memory, so it is its own document kind:
//! read-only, indexed in the background and read by position. Each tab holds
//! one [`app::AppState`] with one file in it; searching, the DSL, the table
//! and the rest work on that state as they always have.

// Test code is outside the coding rules (the rules check requires this exact list).
#![cfg_attr(
    test,
    allow(
        clippy::too_many_lines,
        clippy::excessive_nesting,
        clippy::too_many_arguments,
        clippy::fn_params_excessive_bools,
        clippy::struct_excessive_bools,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::print_stdout,
        clippy::print_stderr
    )
)]

pub mod app;
pub mod document;
pub mod plugin;
pub mod shared;
pub mod ui;

pub use plugin::{LogPlugin, has_old_settings, plugins, shell_settings_from_old_file};
