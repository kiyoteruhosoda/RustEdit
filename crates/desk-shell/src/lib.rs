//! The application shell: tabs, menus, command palette, settings and the
//! plugin host. It knows nothing about what a document is; see [`plugin`].

pub mod app;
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
