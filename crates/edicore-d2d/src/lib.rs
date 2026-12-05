//! # edicore-d2d — Direct2D / DirectWrite backend (spec §7)
//!
//! Implements `edicore-render`'s [`RenderTarget`](edicore_render::RenderTarget)
//! with Direct2D 1.1 + DirectWrite.
//!
//! ## Approach
//!
//! - **Drawing with `DrawGlyphRun` directly** (spec §7.2): `IDWriteTextLayout` and
//!   `ID2D1DeviceContext::DrawText` are not used, because ligatures, kerning and
//!   complex shaping push glyphs off the column grid.
//! - **Forced advances** (spec §7.2): the advance is the integer the renderer computed
//!   as column × `char_width`, used as is.
//! - **`FLIP_SEQUENTIAL`** (spec §7.5): to use `Present1`'s `pDirtyRects` /
//!   `pScrollRect` / `pScrollOffset`. Partial redraw and scroll shifting
//!   depend on this.
//! - **Fixed rendering parameters** (spec §7.4): fixed explicitly, because depending
//!   on system settings would make the output look different on each machine.
//! - **Device loss** (spec §7.6): on `DXGI_ERROR_DEVICE_REMOVED` /
//!   `_RESET`, only the device-dependent resources are recreated. Layout and
//!   font metrics are device-independent, so they are kept.
//!
//! ## Platform
//!
//! Works only on real Windows machines. On non-Windows the whole crate is empty and
//! [`is_available`] returns `false`. It is not built in Linux CI, but
//! `cargo check --target x86_64-pc-windows-msvc` can type-check it.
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

pub use error::{D2dError, Result};

#[cfg(windows)]
mod device;
#[cfg(windows)]
mod font;
#[cfg(windows)]
mod target;

#[cfg(windows)]
pub use device::{DeviceIndependent, DeviceResources, PresentParams};
#[cfg(windows)]
pub use font::FontSet;
#[cfg(windows)]
pub use target::D2dTarget;

/// Whether the Direct2D backend is usable on this platform.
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
