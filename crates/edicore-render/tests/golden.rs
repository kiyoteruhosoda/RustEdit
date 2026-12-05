//! Golden comparison of drawing (spec §1.1 / §11.1).
//!
//! # What this protects
//!
//! It protects "identical content never differs by even one command, whenever and by
//! whichever path it is redrawn" (the rendering stability of spec §1.1) by comparing
//! **the draw instruction list itself**.
//!
//! What used to be checked by eye on real Windows hardware — "do glyphs line up on the
//! column grid" and "are IME clause underlines drawn differently per clause" — can be
//! judged mechanically from the instruction list, because with the integer grid (P3)
//! coordinates are unambiguous.
//!
//! # Why there are two tiers
//!
//! - **Invariant tests**: directly assert *properties that must hold for any input*,
//!   such as "origin.x is always on the column grid". They never fail on an intended
//!   change; if they fail, it is always a bug.
//! - **Golden comparison**: pins the full instruction list. It fails even on intended
//!   changes, but reliably catches *unintended differences*. Reading the diff in review
//!   shows "what changed and how" directly.
//!
//! # Updating the goldens
//!
//! ```bash
//! UPDATE_GOLDEN=1 cargo test -p edicore-render --test golden
//! ```
//!
//! Always read the diff after updating. Updating without reading makes this test meaningless.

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

use std::path::PathBuf;
use std::sync::Arc;

use edicore_layout::WrapMode;
use edicore_layout::{char_columns, AmbiguousWidth};
use edicore_render::sources::{
    ControlCharOptions, ControlCharSource, ImeClause, ImeComposition, ImeSource, LineBreakInfo,
    SearchHit, SearchHitSource, Selection, SelectionSource,
};
use edicore_render::{
    Column, DrawCommand, FontMetrics, FrameParams, ImeClauseKind, LayoutConfig, LayoutPos,
    LayoutRow, LayoutSnapshot, LogicalLine, LogicalPos, RecordingTarget, Renderer, Rgba, Theme,
    Viewport,
};
use edicore_text::{ByteOffset, Document};

// ---------------------------------------------------------------------------
// Scaffolding
// ---------------------------------------------------------------------------

fn metrics() -> FontMetrics {
    FontMetrics::headless() // 8x16 integer grid
}

fn viewport() -> Viewport {
    Viewport {
        width: 480,
        height: 160,
        gutter_width: edicore_render::gutter_width_for(999, metrics(), 3),
        ruler_height: metrics().line_height,
        overview_width: 12,
        scroll_row: 0,
        scroll_col: 0,
        metrics: metrics(),
    }
}

fn snapshot_of(text: &str, wrap: WrapMode) -> Arc<LayoutSnapshot> {
    let doc = Document::from_text(text);
    let config = LayoutConfig {
        wrap,
        ..LayoutConfig::default()
    };
    edicore_layout::LayoutEngine::new(config, metrics()).rebuild_all(&doc)
}

fn golden_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
        .join(format!("{name}.txt"))
}

/// Normalizes line endings to LF.
///
/// A Windows checkout (`core.autocrlf=true`) converts the goldens to CRLF. The draw
/// instruction list is produced with LF, so comparing as-is gives the confusing failure
/// where **all 53 lines match but only the full-text comparison fails** (because
/// `lines()` drops `\r`). `.gitattributes` also pins LF, but we absorb it here too so
/// the result does not depend on checkout settings.
fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n")
}

/// Compares with the golden file. Update with `UPDATE_GOLDEN=1`.
fn assert_golden(name: &str, actual: &str) {
    let path = golden_path(name);
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).expect("create the golden directory");
        }
        std::fs::write(&path, actual).expect("write the golden");
        return;
    }
    let expected = normalize_newlines(&std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "cannot read golden {}: {e}\n\
             create it with UPDATE_GOLDEN=1 cargo test -p edicore-render --test golden",
            path.display()
        )
    }));
    let actual = normalize_newlines(actual);
    if expected != actual {
        // Show the first line that differs; a full-text diff is hard to follow by eye
        let mismatch = expected
            .lines()
            .zip(actual.lines())
            .enumerate()
            .find(|(_, (e, a))| e != a)
            .map(|(i, (e, a))| format!("line {}:\n  expected: {e}\n  actual: {a}", i + 1))
            .unwrap_or_else(|| {
                let (want, got) = (expected.lines().count(), actual.lines().count());
                if want == got {
                    // Every line matches; what remains is trailing spaces or the final newline
                    format!(
                        "all {want} lines match but the full text differs \
                         (trailing spaces or final newline; expected {} bytes / actual {} bytes)",
                        expected.len(),
                        actual.len()
                    )
                } else {
                    format!("line count differs (expected {want} / actual {got})")
                }
            });
        panic!(
            "draw instruction list does not match the golden ({}):\n{mismatch}\n\n\
             if the change is intended, update with UPDATE_GOLDEN=1 and always review the diff",
            path.display()
        );
    }
}

/// Draws one frame and gets the golden text.
fn render_to_text(
    snap: &LayoutSnapshot,
    vp: &Viewport,
    params: &FrameParams<'_>,
    sources: Vec<Arc<dyn edicore_render::DecorationSource + Sync>>,
) -> (String, Vec<DrawCommand>) {
    let mut renderer = Renderer::new(Theme::default());
    for s in sources {
        renderer.add_source(s);
    }
    let mut target = RecordingTarget::new();
    renderer.render(snap, vp, params, &mut target);
    (target.to_golden_text(), target.commands().to_vec())
}

/// Extracts only the glyph runs drawn inside the TextArea clip.
///
/// Trying to tell line-number and ruler runs apart by coordinates (`x < area.x` etc.)
/// stops working when horizontal scrolling pushes the body text off to the left
/// (the overflowing body text is hidden by the clip, but the instructions are still issued).
/// Judging by how the clips are stacked separates them correctly regardless of scrolling.
fn body_runs(
    cmds: &[DrawCommand],
    vp: &Viewport,
) -> Vec<(edicore_render::PixelPos, String, Vec<i32>)> {
    let area = vp.text_area_rect();
    let mut depth_inside: Option<usize> = None;
    let mut depth = 0usize;
    let mut out = Vec::new();
    for cmd in cmds {
        match cmd {
            DrawCommand::PushClip(r) => {
                depth += 1;
                if depth_inside.is_none() && *r == area {
                    depth_inside = Some(depth);
                }
            }
            DrawCommand::PopClip => {
                if depth_inside == Some(depth) {
                    depth_inside = None;
                }
                depth = depth.saturating_sub(1);
            }
            DrawCommand::DrawRun { origin, run, .. } if depth_inside.is_some() => {
                out.push((*origin, run.text.to_string(), run.advances.to_vec()));
            }
            _ => {}
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 1. Column-grid invariants (glyphs aligned to columns)
// ---------------------------------------------------------------------------

/// Body glyphs are always placed on the column grid, and advance is columns × `char_width`.
///
/// If this breaks, you get the bugs first noticed by eye on real hardware, such as
/// "columns drift on lines mixing full- and half-width" or "text after a tab shifts".
#[test]
fn glyph_runs_sit_on_the_column_grid() {
    let m = metrics();
    let vp = viewport();
    let area = vp.text_area_rect();

    // Include every hard case for column computation: half-width/full-width/tab/emoji/
    // combining characters/East Asian Ambiguous/full-width space.
    // A full-width space (U+3000) is not skipped by line continuation (`\` newline), so
    // list one line at a time with `concat!` to keep the intent unambiguous.
    let text = concat!(
        "abc\tあいう\tx\n",
        "日本語ABC123\n",
        "e\u{0301}x🎉y×z\n",
        "\tタブ始まり\n",
        "　全角空白\n",
    );

    for wrap in [WrapMode::NoWrap, WrapMode::FixedColumn(9)] {
        let snap = snapshot_of(text, wrap);
        let (_, cmds) = render_to_text(&snap, &vp, &FrameParams::default(), Vec::new());
        let runs = body_runs(&cmds, &vp);
        assert!(
            !runs.is_empty(),
            "no body runs were drawn at all ({wrap:?})"
        );

        for (origin, text, advances) in &runs {
            // (1) The origin is on the column grid
            assert_eq!(
                (origin.x - area.x).rem_euclid(m.char_width),
                0,
                "run {text:?} has x={} which is not on the column grid ({wrap:?})",
                origin.x
            );
            // (2) The origin is on the row grid
            assert_eq!(
                (origin.y - area.y).rem_euclid(m.line_height),
                0,
                "run {text:?} has y={} which is not on the row grid ({wrap:?})",
                origin.y
            );
            // (3) advance is exactly "that character's columns × char_width"
            let expected: Vec<i32> = text
                .chars()
                .map(|ch| {
                    i32::try_from(char_columns(ch, AmbiguousWidth::Full)).unwrap_or(0)
                        * m.char_width
                })
                .collect();
            assert_eq!(
                advances, &expected,
                "run {text:?} has advances that differ from columns × char_width ({wrap:?})"
            );
            // (4) Tabs have no glyph (are not included in runs)
            assert!(
                !text.contains('\t'),
                "run {text:?} contains a tab ({wrap:?})"
            );
        }
    }
}

/// The runs of each display row go from left to right without overlapping.
///
/// Getting columns wrong when splitting spans (syntax highlighting etc.) makes runs
/// overlap or run backwards. On real hardware it shows up as "characters drawn on top of
/// each other".
#[test]
fn runs_advance_left_to_right_without_overlap() {
    let vp = viewport();
    let snap = snapshot_of("あいうえお\tかきくけこ\nabc def ghi\n", WrapMode::NoWrap);
    let (_, cmds) = render_to_text(&snap, &vp, &FrameParams::default(), Vec::new());
    let runs = body_runs(&cmds, &vp);
    assert!(!runs.is_empty(), "no body runs");

    // Group runs by row (y) and check for overlap in ascending x
    let mut by_row: std::collections::BTreeMap<i32, Vec<(i32, i32, String)>> =
        std::collections::BTreeMap::new();
    for (origin, text, advances) in &runs {
        let width: i32 = advances.iter().sum();
        by_row
            .entry(origin.y)
            .or_default()
            .push((origin.x, width, text.clone()));
    }

    for (y, mut runs) in by_row {
        runs.sort_by_key(|(x, _, _)| *x);
        let mut prev_end = i32::MIN;
        for (x, w, t) in &runs {
            assert!(
                *x >= prev_end,
                "runs overlap at y={y}: x={x} of {t:?} is left of the previous end {prev_end}"
            );
            prev_end = x + w;
        }
    }
}

/// Glyphs stay on the column grid under horizontal scrolling (spec §1.1).
#[test]
fn horizontal_scroll_keeps_the_column_grid() {
    let m = metrics();
    let snap = snapshot_of(
        "あいうえおかきくけこさしすせそabcdefghij\n",
        WrapMode::NoWrap,
    );

    for scroll_col in [0u32, 1, 2, 7] {
        let mut vp = viewport();
        vp.scroll_col = scroll_col;
        let area = vp.text_area_rect();
        let (_, cmds) = render_to_text(&snap, &vp, &FrameParams::default(), Vec::new());
        let runs = body_runs(&cmds, &vp);
        assert!(!runs.is_empty(), "no body runs at scroll_col={scroll_col}");

        for (origin, text, _) in &runs {
            // While scrolled horizontally the body text may overflow to the left (hidden by
            // the clip), but the column grid itself must be kept
            assert_eq!(
                (origin.x - area.x).rem_euclid(m.char_width),
                0,
                "scroll_col={scroll_col}: run {text:?} has x={} off the column grid",
                origin.x
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Golden comparison
// ---------------------------------------------------------------------------

/// Draw instruction list for body text mixing full-width, half-width, tabs and emoji.
#[test]
fn golden_mixed_width_text() {
    let snap = snapshot_of("ab\tあい\tc\n日本語 mixed 123\n🎉x×y\n", WrapMode::NoWrap);
    let (text, _) = render_to_text(&snap, &viewport(), &FrameParams::default(), Vec::new());
    assert_golden("mixed_width_text", &text);
}

/// Control-character visualization symbols (spec §9.8 / E-8).
///
/// Pins that CR / LF / CRLF / EOF / TAB / full-width space are each drawn with a different
/// shape, down to the coordinates of the line segments and rectangles.
#[test]
fn golden_control_char_symbols() {
    let text = "a\tb　c\r\nd\ne\rf";
    let doc = Document::from_text(text);
    let snap = snapshot_of(text, WrapMode::NoWrap);

    let control = Arc::new(ControlCharSource::new(
        Rgba::rgb(160, 160, 160),
        ControlCharOptions {
            show_half_space: true,
            ..ControlCharOptions::default()
        },
    ));
    control.set_line_breaks(LineBreakInfo::new(
        (0..doc.line_count())
            .map(|i| doc.line_break(LogicalLine(i)))
            .collect(),
    ));

    let (out, _) = render_to_text(&snap, &viewport(), &FrameParams::default(), vec![control]);
    assert_golden("control_char_symbols", &out);
}

/// Overlap of selection and search hits (compositing order of layer 2).
#[test]
fn golden_selection_and_search_overlap() {
    let snap = snapshot_of("hello world\nsecond line\n", WrapMode::NoWrap);

    let selection = Arc::new(SelectionSource::new(Rgba::rgb(180, 200, 255)));
    selection.set_selection(Some(Selection::Normal {
        start: LogicalPos {
            line: LogicalLine(0),
            byte: ByteOffset(2),
        },
        end: LogicalPos {
            line: LogicalLine(1),
            byte: ByteOffset(6),
        },
    }));
    let search = Arc::new(SearchHitSource::new(Rgba::rgb(255, 255, 128)));
    search.set_hits(vec![
        SearchHit {
            line: LogicalLine(0),
            bytes: ByteOffset(6)..ByteOffset(11),
        },
        SearchHit {
            line: LogicalLine(1),
            bytes: ByteOffset(0)..ByteOffset(6),
        },
    ]);

    let (out, _) = render_to_text(
        &snap,
        &viewport(),
        &FrameParams::default(),
        vec![selection, search],
    );
    assert_golden("selection_and_search", &out);
}

/// Wrapping and line numbers (no line number on the 2nd and later wrapped rows; spec §9.2).
#[test]
fn golden_wrapped_layout() {
    let snap = snapshot_of(
        "この行は折返します、かなり長い日本語の行です。\nshort\n",
        WrapMode::FixedColumn(12),
    );
    let params = FrameParams {
        active_line: Some(LogicalLine(0)),
        caret_col: Some(Column(4)),
        ..FrameParams::default()
    };
    let (out, _) = render_to_text(&snap, &viewport(), &params, Vec::new());
    assert_golden("wrapped_layout", &out);
}

// ---------------------------------------------------------------------------
// 3. IME clause underlines (an item that used to be checked by eye on real hardware)
// ---------------------------------------------------------------------------

/// Builds the composition string.
///
/// "にほん|ご" — the first 2 chars are converted, the last 2 chars are the focused clause.
fn composition() -> ImeComposition {
    ImeComposition {
        origin: LayoutPos {
            row: LayoutRow(0),
            col: Column(3),
        },
        text: "にほんご".to_owned(),
        clauses: vec![
            ImeClause {
                bytes: 0..6,
                kind: ImeClauseKind::Converted,
            },
            ImeClause {
                bytes: 6..12,
                kind: ImeClauseKind::TargetConverted,
            },
        ],
        caret_byte: 12,
    }
}

/// Underline kinds are drawn differently per clause (spec §8.2 / E-4).
///
/// What was checked by eye on real hardware — "converted = solid / focused clause = double
/// / unconverted = dotted" — is judged by the number and coordinates of the `draw_line`
/// calls actually issued.
#[test]
fn ime_clause_underlines_are_drawn_per_clause() {
    let m = metrics();
    let vp = viewport();
    let area = vp.text_area_rect();
    let snap = snapshot_of("abcdefghijkl\n", WrapMode::NoWrap);

    let underlines = Arc::new(ImeSource::underlines(Rgba::rgb(0, 0, 0)));
    underlines.set_composition(Some(composition()));

    let (_, cmds) = render_to_text(&snap, &vp, &FrameParams::default(), vec![underlines]);

    // Converted clause (columns 3..7): 1 solid line
    // Focused clause   (columns 7..11): double line = 2 solid lines (row bottom and 2px above it)
    let ime_lines: Vec<(i32, i32, i32)> = cmds
        .iter()
        .filter_map(|c| match c {
            DrawCommand::DrawLine { a, b, c: col, .. } if *col == Rgba::rgb(0, 0, 0) => {
                Some((a.x, b.x, a.y))
            }
            _ => None,
        })
        .collect();

    let x_of = |col: u32| area.x + i32::try_from(col).unwrap_or(0) * m.char_width;
    let baseline = area.y + m.line_height - 1;

    // Solid line of the converted clause
    assert!(
        ime_lines.contains(&(x_of(3), x_of(7), baseline)),
        "missing underline of the converted clause (columns 3..7): {ime_lines:?}"
    );
    // Double line of the focused clause (2 lines)
    assert!(
        ime_lines.contains(&(x_of(7), x_of(11), baseline)),
        "missing 1st underline of the focused clause: {ime_lines:?}"
    );
    assert!(
        ime_lines.contains(&(x_of(7), x_of(11), baseline - 2)),
        "missing 2nd underline (double line) of the focused clause: {ime_lines:?}"
    );
}

/// An unconverted clause becomes a dotted line (spec §8.2).
#[test]
fn ime_unconverted_clause_uses_a_dotted_underline() {
    let snap = snapshot_of("abcdefgh\n", WrapMode::NoWrap);
    let underlines = Arc::new(ImeSource::underlines(Rgba::rgb(0, 0, 0)));
    underlines.set_composition(Some(ImeComposition {
        origin: LayoutPos {
            row: LayoutRow(0),
            col: Column(0),
        },
        text: "あい".to_owned(),
        clauses: Vec::new(), // empty = the whole string is one unconverted clause
        caret_byte: 6,
    }));

    let (_, cmds) = render_to_text(
        &snap,
        &viewport(),
        &FrameParams::default(),
        vec![underlines],
    );
    let dashed = cmds.iter().any(|c| {
        matches!(
            c,
            DrawCommand::DrawLine {
                kind: edicore_render::LineKind::Dash,
                ..
            }
        )
    });
    assert!(
        dashed,
        "the unconverted clause is not drawn with a dotted line"
    );
}

/// Pins the whole draw instruction list during IME composition.
///
/// Guarantees that the background fill (hiding the body below) / focused-clause inversion /
/// per-clause underlines / composition caret all appear at the expected coordinates.
#[test]
fn golden_ime_composition() {
    let snap = snapshot_of("abcdefghijkl\n", WrapMode::NoWrap);

    let backgrounds = Arc::new(ImeSource::backgrounds(
        Rgba::rgb(255, 255, 255),
        Rgba::rgb(200, 200, 255),
    ));
    backgrounds.set_composition(Some(composition()));
    let underlines = Arc::new(ImeSource::underlines(Rgba::rgb(0, 0, 0)));
    underlines.set_composition(Some(composition()));

    let (out, _) = render_to_text(
        &snap,
        &viewport(),
        &FrameParams::default(),
        vec![backgrounds, underlines],
    );
    assert_golden("ime_composition", &out);
}

// ---------------------------------------------------------------------------
// 4. Determinism (the premise that makes goldens meaningful)
// ---------------------------------------------------------------------------

/// The same input always produces the same instruction list, however many times it is drawn
/// (spec §1.1).
///
/// If this breaks, the golden comparison itself is meaningless, so it is checked as a premise.
#[test]
fn rendering_is_reproducible() {
    let snap = snapshot_of("あいう\tabc\n日本語\n", WrapMode::FixedColumn(8));
    let vp = viewport();
    let first = render_to_text(&snap, &vp, &FrameParams::default(), Vec::new()).0;
    let second = render_to_text(&snap, &vp, &FrameParams::default(), Vec::new()).0;
    assert_eq!(first, second);
    assert!(!first.is_empty());
}
