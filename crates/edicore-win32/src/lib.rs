//! # edicore-win32 — Win32 shell layer (spec §8)
//!
//! Window via a raw `WndProc`, input translation, IME, DPI, UI Automation.
//!
//! ## Why winit is not used (spec §8.1)
//!
//! - `WM_IME_*` must be handled directly (spec §8.2). Clause info and the choice of
//!   when to call `ImmSetCandidateWindow` are not exposed through winit's abstraction.
//! - `WM_VSCROLL` / `WM_HSCROLL` must be handled with line/column snapping
//!   (spec §8.4). winit's scroll events are in pixels.
//! - Drawing goes through `Present1`, which does not mesh with winit's redraw model.
//!
//! ## Platform-independent parts
//!
//! [`input`] (key → `ViewCommand`), [`scroll`] (wheel-to-line conversion) and
//! [`dpi`] (DPI change and device loss steps) do not depend on Win32 types.
//! They are designed to be unit-testable without a real Windows machine.
//!
//! For the checks on a real machine, see `docs/edicore_windows_verification_ja.md`.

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

mod error;

pub mod dpi;
pub mod input;
pub mod scroll;

pub use error::{Result, Win32Error};

#[cfg(windows)]
mod app;
#[cfg(windows)]
mod clipboard;
#[cfg(windows)]
mod ime;
#[cfg(windows)]
mod uia;
#[cfg(windows)]
mod window;

#[cfg(windows)]
pub use app::EditorWindowHandler;
#[cfg(windows)]
pub use clipboard::Win32Clipboard;
#[cfg(windows)]
pub use ime::{read_composition, read_result, set_candidate_window};
#[cfg(windows)]
pub use uia::{UiaNotifier, UIA_TEXT_CHANGED, UIA_TEXT_SELECTION_CHANGED};
#[cfg(windows)]
pub use window::{enable_per_monitor_dpi_v2, Window, WindowHandler};

/// Whether the Win32 shell is usable on this platform.
#[must_use]
pub fn is_available() -> bool {
    cfg!(windows)
}

#[cfg(test)]
mod tests {
    #[test]
    fn availability_matches_platform() {
        assert_eq!(super::is_available(), cfg!(windows));
    }
}
