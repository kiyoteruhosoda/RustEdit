//! DirectWrite smoke tests on a real Windows machine (spec §5.4 / §7.2 / §7.3).
//!
//! Verifies on a real machine the parts that need neither a GPU nor a window (font loading,
//! metrics computation, glyph resolution, fallback). Checks involving the device and swap
//! chain are done in the `edicore-win32` smoke tests (because they need an `HWND`).
//!
//! On non-Windows the whole file is not compiled.

// Test code is outside the coding rules (the rules check requires this exact list).
#![allow(
    clippy::too_many_lines,
    clippy::excessive_nesting,
    clippy::too_many_arguments,
    clippy::fn_params_excessive_bools,
    clippy::struct_excessive_bools,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout,
    clippy::print_stderr
)]
#![cfg(windows)]

use edicore_d2d::{D2dError, DeviceIndependent, FontSet};

/// Monospace font that always exists on the CI runner.
const MONO: &str = "Consolas";

#[test]
fn direct2d_factory_is_creatable() {
    DeviceIndependent::new().expect("failed to create ID2D1Factory1");
}

/// `FontMetrics` is computed from the advance of `'0'` (spec §5.4).
#[test]
fn font_metrics_come_from_digit_zero_advance() {
    let font = FontSet::new(MONO, 10.0, 96).expect("failed to load Consolas");
    let m = font.metrics();

    assert!(m.char_width > 0, "char_width = {}", m.char_width);
    assert!(m.line_height > 0, "line_height = {}", m.line_height);
    assert!(
        m.baseline > 0 && m.baseline <= m.line_height,
        "baseline {} does not fit within line height {}",
        m.baseline,
        m.line_height
    );
    assert_eq!(m.dpi, 96);

    // Consolas at 10pt @ 96dpi is about 7px per column. Check it is not an extreme value
    // (this fails if the em size unit is mixed up)
    assert!(
        (4..=12).contains(&m.char_width),
        "column width at 10pt/96dpi is unrealistic: {}",
        m.char_width
    );
}

/// Raising the DPI scales the metrics up proportionally (spec §8.3).
#[test]
fn metrics_scale_with_dpi() {
    let mut font = FontSet::new(MONO, 10.0, 96).expect("font");
    let at96 = font.metrics();
    font.set_dpi(10.0, 192).expect("set_dpi");
    let at192 = font.metrics();

    // 2x ± 1px (allowing for rounding error)
    assert!(
        (at192.char_width - at96.char_width * 2).abs() <= 1,
        "96dpi {} → 192dpi {}",
        at96.char_width,
        at192.char_width
    );
    assert!(
        (at192.line_height - at96.line_height * 2).abs() <= 2,
        "96dpi {} → 192dpi {}",
        at96.line_height,
        at192.line_height
    );
    assert_eq!(at192.dpi, 192);
}

/// Characters the primary font has resolve to a glyph ID (including the cache path).
#[test]
fn glyph_indices_resolve_and_cache() {
    let mut font = FontSet::new(MONO, 10.0, 96).expect("font");
    for ch in ['0', 'a', 'Z', '#'] {
        let g = font.glyph_index(ch).expect("glyph_index");
        assert_ne!(g, 0, "the primary font has no glyph for {ch:?}");
        // The second lookup comes from the cache. It must return the same value
        assert_eq!(font.glyph_index(ch).expect("cached"), g);
    }
}

/// Characters missing from the primary font are resolved with a substitute font (spec §7.3).
#[test]
fn fallback_resolves_characters_outside_the_primary_font() {
    let mut font = FontSet::new(MONO, 10.0, 96).expect("font");
    // Consolas has no glyphs for emoji or Japanese
    for ch in ['🎉', '日'] {
        assert_eq!(
            font.glyph_index(ch).expect("glyph_index"),
            0,
            "{ch:?} is in the primary font, which breaks the test's assumption"
        );
        assert!(
            font.fallback_face(ch).is_some(),
            "no substitute font found for {ch:?}"
        );
        // The second lookup comes from the cache
        assert!(font.fallback_face(ch).is_some());
    }
}

/// A nonexistent font yields `FontNotFound` (does not panic).
#[test]
fn missing_font_is_reported_as_an_error() {
    match FontSet::new("この名前のフォントは存在しないはず", 10.0, 96) {
        Ok(_) => panic!("a nonexistent font was loaded"),
        Err(D2dError::FontNotFound(_)) => {}
        Err(e) => panic!("unexpected error: {e}"),
    }
}
