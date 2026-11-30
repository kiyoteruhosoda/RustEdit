//! The look shared by every app built from this repository.

pub mod fonts;
pub mod theme;

/// Icons for commands (Phosphor, regular weight). Each is one character of
/// the icon font that [`fonts::install`] adds to the UI face.
pub mod icons {
    pub use egui_phosphor::regular::*;
}

pub use fonts::FontChoice;
pub use theme::Palette;
