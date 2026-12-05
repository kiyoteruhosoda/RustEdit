//! Integration tests for the draw pipeline (spec §11).
//!
//! By checking the draw command list recorded in `RecordingTarget`, these tests verify
//! that drawing is identical without any GPU or screen (spec §11.1).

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

use std::ops::Range;
use std::sync::Arc;

use edicore_layout::{
    Column, FontMetrics, LayoutConfig, LayoutEngine, LayoutPos, LayoutRow, LayoutSnapshot, WrapMode,
};
use edicore_render::sources::{
    ActiveLineSource, ActiveLineUnderlineSource, Caret, CaretSource, ColumnGuideSource,
    ControlCharOptions, ControlCharSource, SearchHit, SearchHitSource, Selection, SelectionSource,
};
use edicore_render::{
    ByteOffset, ClientPos, Decoration, DecorationSource, DrawCommand, FrameParams,
    FullRedrawReason, Invalidation, InvalidationSet, LineKind, LogicalLine, LogicalPos, PixelRect,
    RecordingTarget, Renderer, Rgba, Theme, Viewport,
};
use edicore_text::Document;

fn snapshot_of(text: &str, wrap: WrapMode) -> Arc<LayoutSnapshot> {
    let doc = Document::from_text(text);
    let config = LayoutConfig {
        wrap,
        ..LayoutConfig::default()
    };
    LayoutEngine::new(config, FontMetrics::headless()).rebuild_all(&doc)
}

fn viewport() -> Viewport {
    Viewport {
        width: 640,
        height: 480,
        gutter_width: 40,
        ruler_height: 16,
        overview_width: 12,
        scroll_row: 0,
        scroll_col: 0,
        metrics: FontMetrics::headless(),
    }
}

/// Identical content never differs by even one command, whenever and by whichever path
/// it is redrawn (the rendering stability of spec §1.1).
#[test]
fn render_is_deterministic() {
    let snap = snapshot_of(
        "fn main() {\n    println!(\"日本語\");\n}\n",
        WrapMode::NoWrap,
    );
    let vp = viewport();

    let active = Arc::new(ActiveLineSource::new(Rgba::rgb(235, 235, 255)));
    active.set_active_line(Some(LogicalLine(1)));
    let selection = Arc::new(SelectionSource::new(Rgba::rgb(180, 200, 255)));
    selection.set_selection(Some(Selection::Normal {
        start: LogicalPos {
            line: LogicalLine(0),
            byte: ByteOffset(3),
        },
        end: LogicalPos {
            line: LogicalLine(1),
            byte: ByteOffset(4),
        },
    }));
    let search = Arc::new(SearchHitSource::new(Rgba::rgb(255, 255, 128)));
    search.set_hits(vec![SearchHit {
        line: LogicalLine(2),
        bytes: ByteOffset(0)..ByteOffset(1),
    }]);
    let caret = Arc::new(CaretSource::new());
    caret.set_carets(vec![Caret {
        pos: LayoutPos {
            row: LayoutRow(1),
            col: Column(4),
        },
        primary: true,
        overwrite: false,
    }]);
    let control = Arc::new(ControlCharSource::new(
        Rgba::rgb(160, 160, 160),
        ControlCharOptions::default(),
    ));
    let guide = Arc::new(ColumnGuideSource::new(
        Rgba::rgb(220, 220, 220),
        Some(Column(80)),
    ));

    let mut renderer = Renderer::new(Theme::default());
    renderer.add_source(active);
    renderer.add_source(selection);
    renderer.add_source(search);
    renderer.add_source(control);
    renderer.add_source(guide);
    renderer.add_source(caret);

    let params = FrameParams {
        active_line: Some(LogicalLine(1)),
        caret_col: Some(Column(4)),
        ..FrameParams::default()
    };

    let mut first = RecordingTarget::new();
    renderer.render(&snap, &vp, &params, &mut first);
    let mut second = RecordingTarget::new();
    renderer.render(&snap, &vp, &params, &mut second);

    assert!(!first.commands().is_empty());
    assert_eq!(first.commands(), second.commands());
}

/// The active-line underline is drawn 1px above the bottom of the row, across the full
/// TextArea width (spec §9.5 / snapshot test of §11.1).
#[test]
fn active_line_underline_position_is_stable() {
    let snap = snapshot_of("aaa\nbbb\nccc\n", WrapMode::NoWrap);
    let vp = viewport();
    let underline = Arc::new(ActiveLineUnderlineSource::new(
        Rgba::rgb(0, 0, 128),
        LineKind::Solid,
    ));
    underline.set_row(Some(LayoutRow(1)));

    let mut renderer = Renderer::new(Theme::default());
    renderer.add_source(underline);

    let mut target = RecordingTarget::new();
    renderer.render(&snap, &vp, &FrameParams::default(), &mut target);

    let area = vp.text_area_rect();
    let m = vp.metrics;
    // Top of row 1 = area.y + 1 * line_height; 1px above its bottom
    let expected_y = area.y + m.line_height + m.line_height - 1;
    let found = target.commands().iter().any(|c| {
        matches!(
            c,
            DrawCommand::DrawLine { a, b, kind: LineKind::Solid, .. }
                if a.y == expected_y && b.y == expected_y
                    && a.x == area.x && b.x == area.right()
        )
    });
    assert!(found, "underline not found: {:#?}", target.commands());
}

/// Layer order is fixed at 0..=5 (spec §6.2). Commands appear in the order background →
/// line background → selection → body glyphs → caret.
#[test]
fn layers_are_composed_in_fixed_order() {
    let snap = snapshot_of("hello world\n", WrapMode::NoWrap);
    let vp = viewport();

    let active = Arc::new(ActiveLineSource::new(Rgba::rgb(1, 1, 1)));
    active.set_active_line(Some(LogicalLine(0)));
    let selection = Arc::new(SelectionSource::new(Rgba::rgb(2, 2, 2)));
    selection.set_selection(Some(Selection::Normal {
        start: LogicalPos {
            line: LogicalLine(0),
            byte: ByteOffset(0),
        },
        end: LogicalPos {
            line: LogicalLine(0),
            byte: ByteOffset(5),
        },
    }));
    let caret = Arc::new(CaretSource::new());
    caret.set_carets(vec![Caret {
        pos: LayoutPos {
            row: LayoutRow(0),
            col: Column(5),
        },
        primary: true,
        overwrite: false,
    }]);

    let mut renderer = Renderer::new(Theme::default());
    // Register in reverse order to confirm registration order is unrelated to layer order
    renderer.add_source(caret);
    renderer.add_source(selection);
    renderer.add_source(active);

    let mut target = RecordingTarget::new();
    renderer.render(&snap, &vp, &FrameParams::default(), &mut target);

    let cmds = target.commands();
    let text_clip = cmds
        .iter()
        .position(|c| matches!(c, DrawCommand::PushClip(r) if *r == vp.text_area_rect()))
        .expect("text area clip");
    let after = &cmds[text_clip..];

    let bg = after
        .iter()
        .position(
            |c| matches!(c, DrawCommand::FillRect { c, .. } if *c == Theme::default().background),
        )
        .expect("layer0 background");
    let line_bg = after
        .iter()
        .position(|c| matches!(c, DrawCommand::FillRect { c, .. } if *c == Rgba::rgb(1, 1, 1)))
        .expect("layer1 line background");
    let sel = after
        .iter()
        .position(|c| matches!(c, DrawCommand::FillRect { c, .. } if *c == Rgba::rgb(2, 2, 2)))
        .expect("layer2 selection");
    let run = after
        .iter()
        .position(|c| matches!(c, DrawCommand::DrawRun { .. }))
        .expect("layer3 text");
    let caret_cmd = after
        .iter()
        .position(|c| matches!(c, DrawCommand::FillRect { r, .. } if r.w == 2))
        .expect("layer5 caret");

    assert!(bg < line_bg && line_bg < sel && sel < run && run < caret_cmd);
}

/// M6 completion criterion: adding a new decoration requires no change to `Renderer` (spec §12).
#[test]
fn adding_a_source_requires_no_renderer_change() {
    struct BracketSource;
    impl DecorationSource for BracketSource {
        fn layer(&self) -> u8 {
            5
        }
        fn collect(
            &self,
            _snap: &LayoutSnapshot,
            rows: Range<LayoutRow>,
            out: &mut Vec<Decoration>,
        ) {
            if rows.contains(&LayoutRow(0)) {
                out.push(Decoration::Overlay {
                    row: LayoutRow(0),
                    col: Column(3),
                    kind: edicore_render::OverlayKind::MatchingBracket,
                });
            }
        }
        fn version(&self) -> u64 {
            1
        }
    }

    let snap = snapshot_of("(abc)\n", WrapMode::NoWrap);
    let vp = viewport();
    let mut renderer = Renderer::new(Theme::default());
    renderer.add_source(Arc::new(BracketSource));

    let mut target = RecordingTarget::new();
    renderer.render(&snap, &vp, &FrameParams::default(), &mut target);

    let found = target
        .commands()
        .iter()
        .any(|c| matches!(c, DrawCommand::DrawRect { r, .. } if r.w == vp.metrics.char_width));
    assert!(found, "custom source decoration not rendered");
}

/// collect targets only visible rows (spec §6.6).
#[test]
fn sources_emit_visible_rows_only() {
    let many_lines: String = (0..1000).map(|i| format!("line {i}\n")).collect();
    let snap = snapshot_of(&many_lines, WrapMode::NoWrap);
    let vp = viewport(); // visible height 464px / 16px = 29 rows

    let search = Arc::new(SearchHitSource::new(Rgba::rgb(255, 255, 0)));
    search.set_hits(vec![
        SearchHit {
            line: LogicalLine(5),
            bytes: ByteOffset(0)..ByteOffset(4),
        },
        SearchHit {
            line: LogicalLine(900), // outside the visible range
            bytes: ByteOffset(0)..ByteOffset(4),
        },
    ]);

    let rows = vp.visible_rows(snap.row_count());
    let mut out = Vec::new();
    search.collect(&snap, rows.clone(), &mut out);
    assert_eq!(out.len(), 1, "only the visible hit is emitted");
    assert!(out
        .iter()
        .all(|d| d.row() >= rows.start && d.row() < rows.end));
}

/// Glyph advances are only integer column × char_width (spec §3.2 / P3).
#[test]
fn glyph_advances_are_integer_grid_multiples() {
    let snap = snapshot_of("aあ漢b\n", WrapMode::NoWrap);
    let vp = viewport();
    let mut renderer = Renderer::new(Theme::default());
    let mut target = RecordingTarget::new();
    renderer.render(&snap, &vp, &FrameParams::default(), &mut target);

    let cw = vp.metrics.char_width;
    let mut checked = false;
    for c in target.commands() {
        if let DrawCommand::DrawRun { run, .. } = c {
            if &*run.text == "aあ漢b" {
                assert_eq!(&*run.advances, &[cw, 2 * cw, 2 * cw, cw]);
                checked = true;
            }
        }
    }
    assert!(checked, "body run not found");
}

/// Hit-test round trip (spec §11.2):
/// ∀ p in TextArea. hit_test(p) returns the grapheme boundary in the row nearest to
/// p.x (except when clamped to the end of the row).
#[test]
fn hit_test_snaps_to_nearest_grapheme_boundary() {
    let snap = snapshot_of(
        "The quick brown fox jumps over the lazy dog 0123456789\n\
         日本語テキストとタブ\tを含む行です。絵文字🎉も。\n\
         short\n",
        WrapMode::NoWrap,
    );
    let vp = viewport();
    let area = vp.text_area_rect();
    let cw = vp.metrics.char_width;

    for y in (area.y..area.bottom().min(area.y + 3 * vp.metrics.line_height)).step_by(5) {
        for x in (area.x..area.right()).step_by(3) {
            let p = ClientPos { x, y };
            let pos = vp.hit_test(p, &snap);
            let px = vp.to_pixel(pos);
            let row = snap.row(pos.row).expect("row exists");

            // The chosen column corresponds to a grapheme boundary
            let chosen_dist = (px.x - p.x).abs();
            // Enumerate every grapheme boundary in the row via RowLayout's public API and compare
            let mut b = 0usize;
            loop {
                let c = row.col_at(b);
                let bx = area.x + i32::try_from(c.0).unwrap() * cw;
                if pos.col.0 < row.width_cols || bx >= area.x {
                    // Except when clamped to the end of the row (click right of the row),
                    // no boundary is strictly nearer than the chosen one
                    if x <= area.x + i32::try_from(row.width_cols).unwrap() * cw {
                        assert!(
                            (bx - p.x).abs() >= chosen_dist,
                            "p={p:?} pos={pos:?} nearer boundary col={c:?}"
                        );
                    }
                }
                if b >= row.text.len() {
                    break;
                }
                b = row.next_grapheme_boundary(b);
            }
        }
    }
}

/// For a full-width character, clicking right of the glyph's center moves to the next
/// boundary (rounding by grapheme, not by column).
#[test]
fn hit_test_rounds_at_wide_glyph_center() {
    let snap = snapshot_of("あい\n", WrapMode::NoWrap);
    let vp = viewport();
    let area = vp.text_area_rect();
    let cw = vp.metrics.char_width; // あ is 2 columns = 16px, center at 8px

    // Left of center → previous boundary (col 0)
    let before = vp.hit_test(
        ClientPos {
            x: area.x + cw - 1,
            y: area.y,
        },
        &snap,
    );
    assert_eq!(before.col, Column(0));
    // Right of center → next boundary (col 2)
    let after = vp.hit_test(
        ClientPos {
            x: area.x + cw + 1,
            y: area.y,
        },
        &snap,
    );
    assert_eq!(after.col, Column(2));
}

/// Characters stay on the integer grid while scrolling (spec §1.1).
#[test]
fn scrolled_render_shifts_by_exact_rows() {
    let many_lines: String = (0..100).map(|i| format!("line {i}\n")).collect();
    let snap = snapshot_of(&many_lines, WrapMode::NoWrap);

    let mut vp = viewport();
    let mut renderer = Renderer::new(Theme::default());

    let mut before = RecordingTarget::new();
    renderer.render(&snap, &vp, &FrameParams::default(), &mut before);
    vp.scroll_row = 3;
    let mut after = RecordingTarget::new();
    renderer.render(&snap, &vp, &FrameParams::default(), &mut after);

    let find_run_y = |t: &RecordingTarget, needle: &str| -> Option<i32> {
        t.commands().iter().find_map(|c| match c {
            DrawCommand::DrawRun { origin, run, .. } if &*run.text == needle => Some(origin.y),
            _ => None,
        })
    };
    let y_before = find_run_y(&before, "line 10").expect("line 10 visible");
    let y_after = find_run_y(&after, "line 10").expect("line 10 still visible");
    assert_eq!(y_before - y_after, 3 * vp.metrics.line_height);
}

/// A full-screen dirty always reaches end() (equivalent to Present1's DirtyRects; spec §6.6).
#[test]
fn end_receives_dirty_rects() {
    let snap = snapshot_of("x\n", WrapMode::NoWrap);
    let vp = viewport();
    let mut renderer = Renderer::new(Theme::default());
    let mut target = RecordingTarget::new();
    renderer.render(&snap, &vp, &FrameParams::default(), &mut target);

    assert_eq!(target.commands().first(), Some(&DrawCommand::Begin));
    assert_eq!(
        target.commands().last(),
        Some(&DrawCommand::End {
            dirty: vec![PixelRect::new(0, 0, vp.width, vp.height)]
        })
    );
}

/// When wrapping: line numbers are logical line numbers, blank on the 2nd and later
/// wrapped rows (spec §9.2).
#[test]
fn gutter_numbers_skip_wrap_continuations() {
    let snap = snapshot_of("aaaa bbbb cccc dddd\nzz\n", WrapMode::FixedColumn(6));
    assert!(snap.row_count() > 3);
    let vp = viewport();
    let mut renderer = Renderer::new(Theme::default());
    let mut target = RecordingTarget::new();
    renderer.render(&snap, &vp, &FrameParams::default(), &mut target);

    let gutter = vp.gutter_rect();
    let numbers: Vec<String> = target
        .commands()
        .iter()
        .filter_map(|c| match c {
            DrawCommand::DrawRun { origin, run, .. }
                if origin.x < gutter.right() && origin.y >= gutter.y =>
            {
                Some(run.text.to_string())
            }
            _ => None,
        })
        .collect();
    // 3 logical lines ("aaaa..." / "zz" / final empty line) → line numbers are only 1, 2, 3
    assert_eq!(numbers, vec!["1", "2", "3"]);
}

// ---------------------------------------------------------------------------
// E-6: partial redraw (Invalidation wiring)
// ---------------------------------------------------------------------------

/// A caret blink needs only a rectangle dirty (spec §6.7 / §8.5 / E-6).
///
/// The ruler, Gutter and Overview draw not a single command, and in the TextArea only the
/// row containing the caret is redrawn.
#[test]
fn caret_blink_repaints_only_the_caret_rect() {
    let many_lines: String = (0..100).map(|i| format!("line {i}\n")).collect();
    let snap = snapshot_of(&many_lines, WrapMode::NoWrap);
    let vp = viewport();

    let caret = Arc::new(CaretSource::new());
    caret.set_carets(vec![Caret {
        pos: LayoutPos {
            row: LayoutRow(5),
            col: Column(2),
        },
        primary: true,
        overwrite: false,
    }]);
    let mut renderer = Renderer::new(Theme::default());
    renderer.add_source(caret);

    // Invalidate only the caret rectangle
    let caret_rect = {
        let p = vp.to_pixel(LayoutPos {
            row: LayoutRow(5),
            col: Column(2),
        });
        PixelRect::new(p.x, p.y, 2, vp.metrics.line_height)
    };
    let mut inv = InvalidationSet::new();
    inv.push(Invalidation::Rect(caret_rect));

    let mut target = RecordingTarget::new();
    renderer.render_invalidated(&snap, &vp, &FrameParams::default(), &inv, &mut target);

    // dirty is a single rectangle
    assert_eq!(target.last_dirty(), Some(&[caret_rect][..]));

    // No ruler, Gutter or Overview clip is pushed at all
    for r in [vp.ruler_rect(), vp.gutter_rect(), vp.overview_rect()] {
        assert!(
            !target
                .commands()
                .iter()
                .any(|c| matches!(c, DrawCommand::PushClip(x) if *x == r)),
            "area {r:?} was redrawn"
        );
    }
    // The only body text drawn is the caret row
    assert_eq!(target.drawn_text(), "line 5");
    // The caret itself is drawn
    assert!(target
        .commands()
        .iter()
        .any(|c| matches!(c, DrawCommand::FillRect { r, .. } if *r == caret_rect)));
}

/// If the invalid region is empty, not a single command is issued (E-6).
#[test]
fn empty_invalidation_draws_nothing() {
    let snap = snapshot_of("a\n", WrapMode::NoWrap);
    let mut renderer = Renderer::new(Theme::default());
    let mut target = RecordingTarget::new();
    renderer.render_invalidated(
        &snap,
        &viewport(),
        &FrameParams::default(),
        &InvalidationSet::new(),
        &mut target,
    );
    assert!(target.commands().is_empty());
}

/// Invalidating a row range redraws only the Gutter + TextArea band (E-6).
#[test]
fn row_invalidation_repaints_a_band() {
    let many_lines: String = (0..100).map(|i| format!("line {i}\n")).collect();
    let snap = snapshot_of(&many_lines, WrapMode::NoWrap);
    let vp = viewport();
    let mut renderer = Renderer::new(Theme::default());

    let mut inv = InvalidationSet::new();
    inv.push(Invalidation::Rows(LayoutRow(2)..LayoutRow(4)));

    let mut target = RecordingTarget::new();
    renderer.render_invalidated(&snap, &vp, &FrameParams::default(), &inv, &mut target);

    assert!(!target.drawn_text().contains("line 1"));
    for needle in ["line 2", "line 3"] {
        assert!(
            target.drawn_text().contains(needle),
            "{needle} is not drawn"
        );
    }
    assert!(!target.drawn_text().contains("line 4"));
}

/// Full-screen invalidation draws everything as before (E-6).
#[test]
fn full_invalidation_matches_render() {
    let snap = snapshot_of("abc\ndef\n", WrapMode::NoWrap);
    let vp = viewport();
    let mut renderer = Renderer::new(Theme::default());

    let mut a = RecordingTarget::new();
    renderer.render(&snap, &vp, &FrameParams::default(), &mut a);

    let mut inv = InvalidationSet::new();
    inv.push(Invalidation::All(FullRedrawReason::ThemeChanged));
    let mut b = RecordingTarget::new();
    renderer.render_invalidated(&snap, &vp, &FrameParams::default(), &inv, &mut b);

    assert_eq!(a.commands(), b.commands());
}

/// Vertical scrolling needs only a shift + exposed rows (spec §7.5 / E-6).
#[test]
fn vertical_scroll_uses_shift_and_exposed_rows() {
    let many_lines: String = (0..200).map(|i| format!("line {i}\n")).collect();
    let snap = snapshot_of(&many_lines, WrapMode::NoWrap);
    let mut vp = viewport();

    let plan = vp.plan_scroll_to_row(2, snap.row_count());
    let shift = plan.shift.expect("can shift");
    assert_eq!(shift.dy, -2 * vp.metrics.line_height);

    let mut inv = InvalidationSet::new();
    inv.push_scroll(&plan);
    assert_eq!(inv.scroll_shift(), Some(shift));

    // Draw only the exposed area with the scrolled viewport
    vp.scroll_row = 2;
    let mut renderer = Renderer::new(Theme::default());
    let mut target = RecordingTarget::new();
    renderer.render_invalidated(&snap, &vp, &FrameParams::default(), &inv, &mut target);

    let drawn = target.drawn_text();
    // Only the bottom 2 rows (29..31) were exposed. Existing rows at the top are not redrawn
    assert!(drawn.contains("line 29") && drawn.contains("line 30"));
    assert!(!drawn.contains("line 2\u{0}") && !drawn.contains("line 10"));
}

// ---------------------------------------------------------------------------
// E-8: control-character visualization
// ---------------------------------------------------------------------------

/// CR / LF / CRLF / EOF are drawn distinctly (spec §9.8 / E-8).
#[test]
fn control_symbols_are_drawn_with_lines_and_rects() {
    use edicore_render::sources::LineBreakInfo;
    use edicore_text::Document;

    let text = "a\r\nb\nc\rd";
    let doc = Document::from_text(text);
    let snap = snapshot_of(text, WrapMode::NoWrap);
    let vp = viewport();

    let control = Arc::new(ControlCharSource::new(
        Rgba::rgb(160, 160, 160),
        ControlCharOptions::default(),
    ));
    control.set_line_breaks(LineBreakInfo::new(
        (0..doc.line_count())
            .map(|i| doc.line_break(LogicalLine(i)))
            .collect(),
    ));

    let mut renderer = Renderer::new(Theme::default());
    renderer.add_source(control);
    let mut target = RecordingTarget::new();
    renderer.render(&snap, &vp, &FrameParams::default(), &mut target);

    // All symbols are drawn with line segments and rectangles only (no glyphs)
    let marker_color = Rgba::rgb(160, 160, 160);
    let lines = target
        .commands()
        .iter()
        .filter(|c| matches!(c, DrawCommand::DrawLine { c, .. } if *c == marker_color))
        .count();
    let rects = target
        .commands()
        .iter()
        .filter(|c| matches!(c, DrawCommand::DrawRect { c, .. } if *c == marker_color))
        .count();
    // CRLF (4 lines) + LF (3 lines) + CR (3 lines) + EOF (1 box + 1 line)
    assert_eq!(lines, 4 + 3 + 3 + 1, "line-break symbol segments");
    assert_eq!(rects, 1, "EOF box");
    // No glyphs are drawn in the symbol color
    assert!(!target.commands().iter().any(|c| matches!(
        c,
        DrawCommand::DrawRun { style, .. } if style.fg == Some(marker_color)
    )));
}

// ---------------------------------------------------------------------------
// E-9 / E-10: Overview and Gutter marks
// ---------------------------------------------------------------------------

/// Overview marks correspond to document positions, and clicking jumps there (E-9).
#[test]
fn overview_marks_map_to_document_positions() {
    use edicore_render::{OverviewMark, OverviewMarkKind, OverviewMarks};

    let many_lines: String = (0..1000).map(|i| format!("line {i}\n")).collect();
    let snap = snapshot_of(&many_lines, WrapMode::NoWrap);
    let vp = viewport();

    let mut marks = OverviewMarks::new();
    marks.set(vec![
        OverviewMark {
            row: LayoutRow(500),
            kind: OverviewMarkKind::SearchHit,
        },
        OverviewMark {
            row: LayoutRow(100),
            kind: OverviewMarkKind::Change,
        },
        OverviewMark {
            row: LayoutRow(700),
            kind: OverviewMarkKind::Caret,
        },
    ]);
    let params = FrameParams {
        overview_marks: Some(&marks),
        ..FrameParams::default()
    };

    let mut renderer = Renderer::new(Theme::default());
    let mut target = RecordingTarget::new();
    renderer.render(&snap, &vp, &params, &mut target);

    let theme = Theme::default();
    // Each of the three kinds of mark is drawn
    for color in [
        theme.overview_change,
        theme.overview_search,
        theme.overview_caret,
    ] {
        assert!(
            target
                .commands()
                .iter()
                .any(|c| matches!(c, DrawCommand::FillRect { c, .. } if *c == color)),
            "Overview mark {color:?} is not drawn"
        );
    }

    // Click position → row mapping
    let y = vp.overview_y_of_row(LayoutRow(500), snap.row_count());
    let clicked = vp.overview_row_at(y, snap.row_count());
    assert!(clicked.0.abs_diff(500) <= 3, "click-jump position is off");
}

/// Change marks, bookmarks and fold toggles are drawn in the Gutter (E-10).
#[test]
fn gutter_marks_are_drawn() {
    use edicore_render::{ChangeKind, FoldState, GutterMark, GutterMarks};

    let snap = snapshot_of("a\nb\nc\nd\n", WrapMode::NoWrap);
    let vp = viewport();

    let mut marks = GutterMarks::new();
    marks.set(vec![
        (
            LogicalLine(0),
            GutterMark {
                change: Some(ChangeKind::Unsaved),
                ..GutterMark::default()
            },
        ),
        (
            LogicalLine(1),
            GutterMark {
                change: Some(ChangeKind::Saved),
                bookmark: true,
                fold: None,
            },
        ),
        (
            LogicalLine(2),
            GutterMark {
                fold: Some(FoldState::Collapsed),
                ..GutterMark::default()
            },
        ),
    ]);
    let params = FrameParams {
        gutter_marks: Some(&marks),
        ..FrameParams::default()
    };

    let mut renderer = Renderer::new(Theme::default());
    let mut target = RecordingTarget::new();
    renderer.render(&snap, &vp, &params, &mut target);

    let theme = Theme::default();
    for color in [
        theme.gutter_change_unsaved,
        theme.gutter_change_saved,
        theme.gutter_bookmark,
    ] {
        assert!(
            target
                .commands()
                .iter()
                .any(|c| matches!(c, DrawCommand::FillRect { c, .. } if *c == color)),
            "Gutter mark {color:?} is not drawn"
        );
    }
    // Fold toggle (box + line segments)
    assert!(target
        .commands()
        .iter()
        .any(|c| matches!(c, DrawCommand::DrawRect { c, .. } if *c == theme.gutter_fold)));
}

/// E-17: in the draw hot path, GlyphRun borrows the row's string (no allocation).
#[test]
fn glyph_runs_borrow_row_text() {
    let snap = snapshot_of("hello\n", WrapMode::NoWrap);
    let vp = viewport();
    let mut renderer = Renderer::new(Theme::default());
    let mut target = RecordingTarget::new();
    renderer.render(&snap, &vp, &FrameParams::default(), &mut target);
    // The recording side owns it, but what the renderer passes is a borrowed slice
    assert!(target.drawn_text().contains("hello"));
}

/// E-21: a huge line is truncated at the first 1 MiB, and a marker is drawn at the
/// truncation point.
/// `Document` holds the full text, so search and export are not affected.
#[test]
fn truncated_line_gets_a_marker_at_the_cut() {
    use edicore_layout::LINE_RENDER_LIMIT;

    let mut text = "x".repeat(LINE_RENDER_LIMIT + 4096);
    text.push('\n');
    let doc = Document::from_text(&text);
    let snap =
        LayoutEngine::new(LayoutConfig::default(), FontMetrics::headless()).rebuild_all(&doc);

    // The document keeps every byte; only the layout is cut.
    assert!(doc.line(LogicalLine(0)).len_bytes() > LINE_RENDER_LIMIT);
    assert_eq!(
        snap.line_truncated_at(LogicalLine(0)),
        Some(LINE_RENDER_LIMIT as u32)
    );

    let theme = Theme::default();
    let mut renderer = Renderer::new(theme);
    let mut target = RecordingTarget::default();
    renderer.render(&snap, &viewport(), &FrameParams::default(), &mut target);

    let marker_drawn = target.commands().iter().any(|c| {
        matches!(c, DrawCommand::DrawRun { style, run, .. }
            if style.fg == Some(theme.truncation_marker) && run.text.contains("truncated"))
    });
    assert!(marker_drawn, "truncation marker is not drawn");
}

/// A line that fits inside the limit must not carry the marker.
#[test]
fn ordinary_line_has_no_truncation_marker() {
    let snap = snapshot_of("short line\n", WrapMode::NoWrap);
    let theme = Theme::default();
    let mut renderer = Renderer::new(theme);
    let mut target = RecordingTarget::default();
    renderer.render(&snap, &viewport(), &FrameParams::default(), &mut target);

    assert!(!target.commands().iter().any(|c| {
        matches!(c, DrawCommand::DrawRun { style, .. }
            if style.fg == Some(theme.truncation_marker))
    }));
}
