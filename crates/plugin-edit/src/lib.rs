//! Text editing for the desk shell.
//!
//! [`features::edit::EditPlugin`] brings the text document kind. Everything
//! else in `features` is written against the same plugin contract any other
//! plugin would use, and can be switched off in Settings.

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

pub mod document;
pub mod encoding;
pub mod features;
mod keys;
pub mod shared;
mod target;

use std::path::Path;

use desk_shell::Plugin;

/// The plugins that make up the editor, in menu order.
pub fn plugins(config_dir: &Path) -> Vec<Box<dyn Plugin>> {
    let shared = shared::EditShared::new();
    vec![
        Box::new(features::edit::EditPlugin::new(shared.clone())),
        // Before Recovery: what the workspace keeps, Recovery must leave.
        Box::new(features::workspace::WorkspacePlugin::new(shared.clone())),
        Box::new(features::recovery::RecoveryPlugin::new(
            config_dir.join("recovery"),
            shared.clone(),
        )),
        Box::new(features::disk_changes::DiskChangesPlugin::new()),
        Box::new(features::find::FindPlugin::new(shared.clone())),
        Box::new(features::grep::GrepPlugin::new(shared.clone())),
        Box::new(features::goto::GotoPlugin::new()),
        Box::new(features::date_time::DateTimePlugin::new()),
        Box::new(features::text_tools::TextToolsPlugin::new()),
        Box::new(features::external::ExternalToolsPlugin::new(
            config_dir.join("tools"),
        )),
        Box::new(features::active_line::ActiveLinePlugin::new(shared.clone())),
        Box::new(features::paper_bands::PaperBandsPlugin::new(shared.clone())),
        Box::new(features::whitespace::WhitespacePlugin::new(shared.clone())),
        Box::new(features::log_syntax::LogSyntaxPlugin::new(shared.clone())),
        Box::new(features::stats::StatsPlugin::new()),
    ]
}
