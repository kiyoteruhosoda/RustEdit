//! Property tests for coordinate conversion (spec §11.2 / E-14).
//!
//! Verifies invariants such as `to_logical(to_layout(pos)) == pos` (with NoWrap) on random
//! documents containing Japanese, emoji, combining characters, and tabs.
//!
//! Since this uses `proptest`, any counterexample found is shrunk automatically and the
//! minimal reproducing case is reported. Failing cases are recorded in
//! `crates/edicore-layout/tests/roundtrip_property.proptest-regressions` and
//! automatically re-verified in later test runs.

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

use edicore_layout::{
    CharIndex, Column, FontMetrics, LayoutConfig, LayoutEngine, LayoutPos, LayoutRow,
    LayoutSnapshot, WrapMode,
};
use edicore_text::{ByteOffset, Document, LogicalLine, LogicalPos};
use proptest::prelude::*;
use unicode_segmentation::UnicodeSegmentation;

/// Positions a caret can take = grapheme cluster boundaries (+ end of line).
/// The inside of combining characters or ZWJ sequences cannot be expressed in column
/// coordinates, so it is excluded (spec §5.2: splits always happen at grapheme cluster
/// boundaries).
fn caret_positions(line_text: &str) -> Vec<usize> {
    line_text
        .grapheme_indices(true)
        .map(|(b, _)| b)
        .chain([line_text.len()])
        .collect()
}

/// Vocabulary of graphemes covering the hard cases of layout.
const ALPHABET: &[&str] = &[
    "a",
    "Z",
    "0",
    " ",
    "\t",
    "あ",
    "漢",
    "ー",
    "。",
    "「",
    "🎉",
    "👨\u{200D}👩\u{200D}👧",
    "e\u{0301}",
    "。\u{0301}", // line-start kinsoku char + combining char (kinsoku grapheme boundary check)
    "　",
    "×",
];

/// Vocabulary of line breaks. Every kind `ropey` treats as a line boundary (E-16).
const BREAKS: &[&str] = &["\n", "\r\n", "\r", "\u{0B}", "\u{0C}", "\u{85}", "\u{2028}"];

prop_compose! {
    /// Text for one logical line (without a line break).
    fn line_text(max_len: usize)(
        parts in prop::collection::vec(prop::sample::select(ALPHABET), 0..=max_len),
    ) -> String {
        parts.concat()
    }
}

prop_compose! {
    /// A random multi-line document.
    fn document_text(max_lines: usize, max_len: usize)(
        lines in prop::collection::vec((line_text(max_len), prop::sample::select(BREAKS)), 1..=max_lines),
        trailing in any::<bool>(),
    ) -> String {
        let mut text = String::new();
        let last = lines.len() - 1;
        for (i, (line, brk)) in lines.iter().enumerate() {
            text.push_str(line);
            if i < last || trailing {
                text.push_str(brk);
            }
        }
        text
    }
}

fn wrap_strategy() -> impl Strategy<Value = WrapMode> {
    prop_oneof![
        Just(WrapMode::NoWrap),
        (2u32..24).prop_map(WrapMode::FixedColumn),
    ]
}

fn snapshot(text: &str, wrap: WrapMode) -> (Document, std::sync::Arc<LayoutSnapshot>) {
    let doc = Document::from_text(text);
    let config = LayoutConfig {
        wrap,
        ..LayoutConfig::default()
    };
    let snap = LayoutEngine::new(config, FontMetrics::headless()).rebuild_all(&doc);
    (doc, snap)
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        max_shrink_iters: 4096,
        ..ProptestConfig::default()
    })]

    /// With NoWrap, logical ↔ layout conversion is a perfect round trip (spec §3.3).
    #[test]
    fn logical_layout_roundtrip_nowrap(text in document_text(12, 24)) {
        let (doc, snap) = snapshot(&text, WrapMode::NoWrap);
        for line_no in 0..doc.line_count() {
            let line = LogicalLine(line_no);
            let line_text: String = doc.line(line).into();
            for b in caret_positions(&line_text) {
                let pos = LogicalPos { line, byte: ByteOffset(u32::try_from(b).unwrap_or(0)) };
                prop_assert_eq!(snap.to_logical(snap.to_layout(pos)), pos);
            }
        }
    }

    /// Even when wrapping, passing the result of to_layout through to_logical returns the original
    /// logical position (boundaries resolve to the line start side. spec §3.3).
    #[test]
    fn logical_layout_roundtrip_wrapped(
        text in document_text(8, 24),
        limit in 2u32..24,
    ) {
        let (doc, snap) = snapshot(&text, WrapMode::FixedColumn(limit));
        for line_no in 0..doc.line_count() {
            let line = LogicalLine(line_no);
            let line_text: String = doc.line(line).into();
            for b in caret_positions(&line_text) {
                let pos = LogicalPos { line, byte: ByteOffset(u32::try_from(b).unwrap_or(0)) };
                prop_assert_eq!(snap.to_logical(snap.to_layout(pos)), pos);
            }
        }
    }

    /// Layout invariants (spec §11.3) hold for every display row.
    #[test]
    fn layout_invariants_hold(
        text in document_text(8, 24),
        wrap in wrap_strategy(),
    ) {
        let (doc, snap) = snapshot(&text, wrap);
        prop_assert_eq!(snap.line_count(), doc.line_count());
        let mut seen_rows = 0u32;
        for row in snap.iter_rows() {
            seen_rows += 1;
            // col_of_byte is monotonically non-decreasing
            prop_assert!(row.col_of_byte.windows(2).all(|w| w[0] <= w[1]));
            prop_assert_eq!(row.col_of_byte.len(), row.text.len() + 1);
            prop_assert_eq!(row.width_cols, row.col_of_byte[row.text.len()]);
            // start_byte of a wrapped row is a grapheme cluster boundary (spec §11.3)
            let line_text: String = doc.line(row.source).into();
            prop_assert!(
                caret_positions(&line_text).contains(&(row.start_byte.0 as usize)),
                "start_byte {} is not a grapheme boundary: {:?}", row.start_byte.0, line_text
            );
        }
        prop_assert_eq!(seen_rows, snap.row_count());
    }

    /// Concatenating the wrapped rows gives back the original logical line text (no chars lost
    /// or duplicated).
    #[test]
    fn wrapped_rows_reconstruct_line(
        text in document_text(8, 32),
        limit in 2u32..16,
    ) {
        let (doc, snap) = snapshot(&text, WrapMode::FixedColumn(limit));
        for line_no in 0..doc.line_count() {
            let line = LogicalLine(line_no);
            let expected: String = doc.line(line).into();
            let layout = snap.line(line).expect("row layout");
            let joined: String = layout.rows().iter().map(|r| &*r.text).collect();
            prop_assert_eq!(&joined, &expected);
            // start_byte is contiguous with the end of the previous row
            let mut at = 0usize;
            for r in layout.rows() {
                prop_assert_eq!(r.start_byte.0 as usize, at);
                at += r.text.len();
            }
        }
    }

    /// Even after repeated edits, incremental application always matches a full rebuild.
    #[test]
    fn incremental_apply_equals_rebuild(
        text in document_text(10, 20),
        wrap in wrap_strategy(),
        edits in prop::collection::vec(
            (any::<prop::sample::Index>(), 0usize..6, prop::sample::select(ALPHABET), any::<bool>()),
            1..12,
        ),
    ) {
        let mut doc = Document::from_text(&text);
        let config = LayoutConfig { wrap, ..LayoutConfig::default() };
        let mut engine = LayoutEngine::new(config, FontMetrics::headless());
        engine.rebuild_all(&doc);

        for (idx, span, insert, with_newline) in edits {
            let len = doc.len_chars();
            let a = idx.index(len + 1);
            let b = (a + span).min(len);
            let ins = if with_newline { format!("{insert}\n") } else { (*insert).to_owned() };
            let delta = doc.edit_at(CharIndex(a)..CharIndex(b), &ins, 0);
            let snap = engine.apply(&doc, &delta);
            let full = LayoutEngine::new(config, FontMetrics::headless()).rebuild_all(&doc);
            let got: Vec<_> = snap.iter_rows().collect();
            let want: Vec<_> = full.iter_rows().collect();
            prop_assert_eq!(got, want, "edit {}..{} {:?}", a, b, ins);
        }
    }
}

/// Even when a CRLF pair is split or joined at an edit boundary, incremental application and
/// a full rebuild match (EditDelta's line count derivation treats the rope as authoritative).
///
/// These are boundary values random sampling cannot deliberately hit, so they are explicit cases.
#[test]
fn incremental_apply_handles_crlf_boundary_edits() {
    let cases: &[(&str, usize, usize, &str)] = &[
        ("a\r\nb", 2, 2, "X"),     // insert between \r and \n (splits the pair)
        ("a\r\nb", 2, 3, ""),      // delete only the \n of CRLF
        ("a\r\nb", 1, 2, ""),      // delete only the \r of CRLF
        ("a\r", 2, 2, "\nX"),      // insert \n right after a trailing \r (joins the pair)
        ("a\nb", 1, 1, "\r"),      // insert \r right before \n (joins the pair)
        ("a\r\nb\r\nc", 5, 7, ""), // delete across CRLF
        ("a\r\u{85}b", 1, 2, ""),  // delete only the CR of CR + NEL (2 line breaks)
    ];
    for &(init, s, e, ins) in cases {
        let mut doc = Document::from_text(init);
        let mut engine = LayoutEngine::new(LayoutConfig::default(), FontMetrics::headless());
        engine.rebuild_all(&doc);
        let delta = doc.edit_at(CharIndex(s)..CharIndex(e), ins, 0);
        let snap = engine.apply(&doc, &delta);
        let full =
            LayoutEngine::new(LayoutConfig::default(), FontMetrics::headless()).rebuild_all(&doc);
        let got: Vec<_> = snap.iter_rows().collect();
        let want: Vec<_> = full.iter_rows().collect();
        assert_eq!(got, want, "init={init:?} edit {s}..{e} insert {ins:?}");
    }
}

/// Order of coordinate types (hit testing and visible range computation depend on it).
#[test]
fn column_types_are_ordered() {
    assert!(Column(1) < Column(2));
    assert!(LayoutRow(0) < LayoutRow(1));
    let _ = LayoutPos {
        row: LayoutRow(0),
        col: Column(0),
    };
}
