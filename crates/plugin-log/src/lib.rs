//! Log viewing for the desk shell.
//!
//! A log can be far larger than memory, so it is its own document kind:
//! read-only, indexed in the background and read by position. Each tab holds
//! one [`app::AppState`] with one file in it; searching, the DSL, the table
//! and the rest work on that state as they always have.

pub mod app;
pub mod document;
pub mod plugin;
pub mod shared;
pub mod ui;

pub use plugin::{LogPlugin, has_old_settings, plugins, shell_settings_from_old_file};
