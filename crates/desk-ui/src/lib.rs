//! The look shared by every app built from this repository.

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

pub mod fonts;
pub mod theme;

/// Icons for commands (Phosphor, regular weight). Each is one character of
/// the icon font that [`fonts::install`] adds to the UI face.
pub mod icons {
    pub use egui_phosphor::regular::*;
}

pub use fonts::FontChoice;
pub use theme::Palette;
