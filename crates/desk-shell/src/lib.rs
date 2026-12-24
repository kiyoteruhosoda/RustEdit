//! The application shell: tabs, menus, command palette, settings and the
//! plugin host. It knows nothing about what a document is; see [`plugin`].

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
pub mod flight;
pub mod ime;
pub mod instance;
pub mod menu;
pub mod plugin;
pub mod settings;

pub use app::{CloseAnswer, ShellApp, ShellConfig};
pub use plugin::{
    Action, Actions, CONTEXT_MENU, CommandSpec, ContextItem, Cx, Display, DocumentProvider,
    DocumentView, Event, FileType, LoadJob, NoticeLevel, Plugin, PluginInfo, Shortcut, WindowFlags,
};
