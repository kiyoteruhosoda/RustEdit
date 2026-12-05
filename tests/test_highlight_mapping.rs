//! Regression tests for P0-1: search-match spans are computed against the
//! *decoded* line, but the LogView lays out the *visualized* line
//! (TAB→`→`, control bytes→`\xNN`, trailing newline→`↵`). Unmapped spans
//! shifted highlights and made line prefixes disappear entirely.
//!
//! `VisualPositionMap` must translate decoded byte offsets into visual
//! byte offsets that always land on char boundaries of the visual string.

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

use rust_log_view::render::byte_renderer::{VisualPositionMap, render_line};
use rust_log_view::render::render_span::{RenderConfig, RenderSpan};

fn visual_text(s: &str, config: &RenderConfig) -> String {
    render_line(s, config)
        .iter()
        .map(RenderSpan::text)
        .collect()
}

fn cfg() -> RenderConfig {
    RenderConfig::default()
}

#[test]
fn tab_line_maps_match_after_tab() {
    // The review's reproduction: decoded "a\tERROR\n" → visual "a→ERROR↵".
    // The match on "ERROR" is (2, 7) in decoded coords, (4, 9) in visual.
    let decoded = "a\tERROR\n";
    let config = cfg();
    let visual = visual_text(decoded, &config);
    assert_eq!(visual, "a→ERROR↵");

    let map = VisualPositionMap::build(decoded, &config);
    let mapped = map.map_span((2, 7)).expect("span must survive mapping");
    assert_eq!(&visual[mapped.0..mapped.1], "ERROR");
}

#[test]
fn match_before_tab_is_unshifted() {
    let decoded = "ERROR\tdetails\n";
    let config = cfg();
    let visual = visual_text(decoded, &config);
    let map = VisualPositionMap::build(decoded, &config);
    let mapped = map.map_span((0, 5)).unwrap();
    assert_eq!(&visual[mapped.0..mapped.1], "ERROR");
}

#[test]
fn match_covering_tab_expands_over_replacement() {
    let decoded = "ab\tcd\n";
    let config = cfg();
    let visual = visual_text(decoded, &config);
    let map = VisualPositionMap::build(decoded, &config);
    // Span "b\tc" (1..4) must cover "b→c" in the visual string.
    let mapped = map.map_span((1, 4)).unwrap();
    assert_eq!(&visual[mapped.0..mapped.1], "b→c");
}

#[test]
fn control_char_line_maps_correctly() {
    // ESC (1 byte) renders as "\x1B" (4 bytes) — everything after shifts.
    let decoded = "a\x1bERROR\n";
    let config = cfg();
    let visual = visual_text(decoded, &config);
    assert_eq!(visual, "a\\x1BERROR↵");
    let map = VisualPositionMap::build(decoded, &config);
    let mapped = map.map_span((2, 7)).unwrap();
    assert_eq!(&visual[mapped.0..mapped.1], "ERROR");
}

#[test]
fn japanese_text_with_fullwidth_space_maps_correctly() {
    // "エラー" starts at byte 3+3=6... decoded: "あ\u{3000}エラー\n".
    // U+3000 (3 bytes) renders as "␣" (3 bytes) — same width, offsets keep.
    let decoded = "あ\u{3000}エラー\n";
    let config = cfg();
    let visual = visual_text(decoded, &config);
    let map = VisualPositionMap::build(decoded, &config);
    let start = "あ\u{3000}".len();
    let end = start + "エラー".len();
    let mapped = map.map_span((start, end)).unwrap();
    assert_eq!(&visual[mapped.0..mapped.1], "エラー");
}

#[test]
fn span_touching_trailing_newline_clamps_to_body_end() {
    // A Contains match on "ERROR\n" would include the newline byte; the
    // visual end must clamp to the body (never cover the ↵ symbol).
    let decoded = "ERROR\n";
    let config = cfg();
    let visual = visual_text(decoded, &config);
    let map = VisualPositionMap::build(decoded, &config);
    let mapped = map.map_span((0, 6)).unwrap();
    assert_eq!(&visual[mapped.0..mapped.1], "ERROR");
}

#[test]
fn mapped_positions_are_always_char_boundaries() {
    let decoded = "日本語\tログ\x00エラー\u{3000}行\n";
    let config = cfg();
    let visual = visual_text(decoded, &config);
    let map = VisualPositionMap::build(decoded, &config);
    for start in 0..decoded.len() {
        for end in start..=decoded.len() {
            if !decoded.is_char_boundary(start) || !decoded.is_char_boundary(end) {
                continue;
            }
            if let Some((vs, ve)) = map.map_span((start, end)) {
                assert!(
                    visual.is_char_boundary(vs) && visual.is_char_boundary(ve),
                    "span ({start},{end}) mapped to non-boundary ({vs},{ve}) in {visual:?}"
                );
                assert!(vs < ve);
            }
        }
    }
}

#[test]
fn whitespace_rendering_disabled_keeps_identity_mapping() {
    let mut config = cfg();
    config.show_whitespace = false;
    // With show_control_chars on, TAB would still render as "\x09" —
    // disable it too so the body passes through verbatim.
    config.show_control_chars = false;
    let decoded = "a\tERROR\n";
    let visual = visual_text(decoded, &config);
    assert_eq!(visual, "a\tERROR↵");
    let map = VisualPositionMap::build(decoded, &config);
    let mapped = map.map_span((2, 7)).unwrap();
    assert_eq!(&visual[mapped.0..mapped.1], "ERROR");
}

#[test]
fn span_entirely_past_truncation_maps_to_none() {
    let mut config = cfg();
    config.max_line_chars = 4;
    let decoded = "abcdEFGH\n";
    let map = VisualPositionMap::build(decoded, &config);
    // "EFGH" lies fully beyond the truncation point — nothing to highlight.
    assert_eq!(map.map_span((4, 8)), None);
}
