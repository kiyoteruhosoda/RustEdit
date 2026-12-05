//! View layer integration tests (spec §12 M4/M5 / E-3).
//!
//! Verifies the completion condition "as a minimal practical editor, 'open, edit, select,
//! copy/paste, save' work" by applying command sequences.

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

use edicore_view::{
    ByteOffset, ClientPos, Clipboard, Document, EditorView, FontMetrics, LayoutConfig, LogicalLine,
    LogicalPos, MemoryClipboard, Motion, ViewCommand, Viewport, WrapMode,
};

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

fn view_of(text: &str) -> EditorView {
    EditorView::with_document(
        Document::from_text(text),
        LayoutConfig::default(),
        FontMetrics::headless(),
        viewport(),
    )
}

fn run(view: &mut EditorView, clip: &mut dyn Clipboard, commands: &[ViewCommand]) {
    for c in commands {
        view.apply(c, clip).expect("apply command");
    }
}

fn mv(motion: Motion) -> ViewCommand {
    ViewCommand::Move {
        motion,
        select: false,
    }
}

fn sel(motion: Motion) -> ViewCommand {
    ViewCommand::Move {
        motion,
        select: true,
    }
}

/// The open -> edit -> save (stringify) sequence works.
#[test]
fn open_edit_and_save_roundtrip() {
    let mut view = view_of("hello\nworld\n");
    let mut clip = MemoryClipboard::new();

    run(
        &mut view,
        &mut clip,
        &[
            mv(Motion::LineEnd),
            ViewCommand::InsertText(" there".to_owned()),
            ViewCommand::InsertNewline,
            ViewCommand::InsertText("new line".to_owned()),
        ],
    );
    assert_eq!(
        view.document().to_string(),
        "hello there\nnew line\nworld\n"
    );
}

/// Backspace / Delete work per grapheme cluster (never split combining characters).
#[test]
fn delete_works_on_grapheme_clusters() {
    let mut view = view_of("aé🎉b");
    let mut clip = MemoryClipboard::new();

    run(&mut view, &mut clip, &[mv(Motion::LineEnd)]);
    // Delete b, 🎉, é, a once each
    for expected in ["aé🎉", "aé", "a", ""] {
        view.apply(
            &ViewCommand::Delete(edicore_view::DeleteUnit::PrevChar),
            &mut clip,
        )
        .expect("delete");
        assert_eq!(view.document().to_string(), expected);
    }
    // Deleting further on an empty document does not break it
    view.apply(
        &ViewCommand::Delete(edicore_view::DeleteUnit::PrevChar),
        &mut clip,
    )
    .expect("delete");
    assert_eq!(view.document().to_string(), "");
}

/// Select -> copy -> paste works.
#[test]
fn select_copy_and_paste() {
    let mut view = view_of("abc\ndef\n");
    let mut clip = MemoryClipboard::new();

    run(
        &mut view,
        &mut clip,
        &[
            sel(Motion::CharRight),
            sel(Motion::CharRight),
            sel(Motion::CharRight),
            ViewCommand::Copy,
        ],
    );
    assert_eq!(clip.contents(), "abc");
    assert_eq!(view.selected_text().as_deref(), Some("abc"));

    run(
        &mut view,
        &mut clip,
        &[mv(Motion::DocEnd), ViewCommand::Paste],
    );
    assert_eq!(view.document().to_string(), "abc\ndef\nabc");
}

/// Cut removes the selection and puts it on the clipboard.
#[test]
fn cut_removes_selection() {
    let mut view = view_of("abcdef");
    let mut clip = MemoryClipboard::new();

    run(
        &mut view,
        &mut clip,
        &[
            sel(Motion::CharRight),
            sel(Motion::CharRight),
            sel(Motion::CharRight),
            ViewCommand::Cut,
        ],
    );
    assert_eq!(clip.contents(), "abc");
    assert_eq!(view.document().to_string(), "def");
    assert!(view.selection().is_none());
}

/// With nothing selected, Copy and Cut take the caret's whole line, line break included,
/// the same as selecting that line; the last line has no break to take.
#[test]
fn copy_and_cut_without_selection_take_the_whole_line() {
    let mut view = view_of("one\ntwo\nthree");
    let mut clip = MemoryClipboard::new();

    // Caret at the start of the first line.
    run(&mut view, &mut clip, &[ViewCommand::Copy]);
    assert_eq!(clip.contents(), "one\n");
    assert_eq!(view.document().to_string(), "one\ntwo\nthree");

    // Anywhere on the line works, and Cut removes the line with its break.
    run(
        &mut view,
        &mut clip,
        &[
            mv(Motion::LineDown),
            mv(Motion::CharRight),
            ViewCommand::Cut,
        ],
    );
    assert_eq!(clip.contents(), "two\n");
    assert_eq!(view.document().to_string(), "one\nthree");

    // The last line.
    run(
        &mut view,
        &mut clip,
        &[mv(Motion::DocEnd), ViewCommand::Cut],
    );
    assert_eq!(clip.contents(), "three");
    assert_eq!(view.document().to_string(), "one\n");

    // An empty last line leaves the clipboard alone.
    run(
        &mut view,
        &mut clip,
        &[mv(Motion::DocEnd), ViewCommand::Copy],
    );
    assert_eq!(clip.contents(), "three");

    // One Ctrl+Z brings the line back.
    run(&mut view, &mut clip, &[ViewCommand::Undo]);
    assert_eq!(view.document().to_string(), "one\nthree");
}

/// Typing with a selection replaces the selection.
#[test]
fn typing_replaces_selection() {
    let mut view = view_of("hello world");
    let mut clip = MemoryClipboard::new();
    run(
        &mut view,
        &mut clip,
        &[
            ViewCommand::SelectAll,
            ViewCommand::InsertText("bye".to_owned()),
        ],
    );
    assert_eq!(view.document().to_string(), "bye");
}

/// Undo / Redo round-trip an edit.
#[test]
fn undo_redo_roundtrip() {
    let mut view = view_of("base\n");
    let mut clip = MemoryClipboard::new();

    run(
        &mut view,
        &mut clip,
        &[mv(Motion::LineEnd), ViewCommand::InsertText("!".to_owned())],
    );
    assert_eq!(view.document().to_string(), "base!\n");
    run(&mut view, &mut clip, &[ViewCommand::Undo]);
    assert_eq!(view.document().to_string(), "base\n");
    run(&mut view, &mut clip, &[ViewCommand::Redo]);
    assert_eq!(view.document().to_string(), "base!\n");
}

/// Vertical moves keep the goal column (returning after passing short lines; spec §3.3).
#[test]
fn vertical_movement_keeps_goal_column() {
    let mut view = view_of("0123456789\nab\n0123456789\n");
    let mut clip = MemoryClipboard::new();

    // To column 8 of line 1
    for _ in 0..8 {
        view.apply(&mv(Motion::CharRight), &mut clip).expect("move");
    }
    assert_eq!(view.caret_layout_pos().col.0, 8);

    // Pass through a short line (column 2)
    view.apply(&mv(Motion::LineDown), &mut clip).expect("down");
    assert_eq!(view.caret_layout_pos().col.0, 2);

    // Back to column 8 on line 3
    view.apply(&mv(Motion::LineDown), &mut clip).expect("down");
    assert_eq!(view.caret_layout_pos().col.0, 8);

    // A horizontal move discards the goal column
    view.apply(&mv(Motion::CharLeft), &mut clip).expect("left");
    view.apply(&mv(Motion::LineUp), &mut clip).expect("up");
    assert_eq!(view.caret_layout_pos().col.0, 2);
}

/// Down on the last row goes to the end of that row; Up then returns to the goal column.
#[test]
fn down_on_last_row_goes_to_line_end() {
    let mut view = view_of("0123456789\nabcdef");
    let mut clip = MemoryClipboard::new();

    for _ in 0..2 {
        view.apply(&mv(Motion::CharRight), &mut clip).expect("move");
    }
    view.apply(&mv(Motion::LineDown), &mut clip).expect("down");
    assert_eq!(
        view.caret_layout_pos().col.0,
        2,
        "first Down keeps the column"
    );

    let out = view.apply(&mv(Motion::LineDown), &mut clip).expect("down");
    assert!(out.caret_moved, "Down on the last row moves the caret");
    assert_eq!(
        view.caret_layout_pos().col.0,
        6,
        "caret is at the end of the last line"
    );

    view.apply(&mv(Motion::LineUp), &mut clip).expect("up");
    assert_eq!(
        view.caret_layout_pos().col.0,
        2,
        "Up returns to the goal column"
    );
}

/// Up on the first row goes to the start of that row; Down then returns to the goal column.
#[test]
fn up_on_first_row_goes_to_line_start() {
    let mut view = view_of("0123456789\nabcdef");
    let mut clip = MemoryClipboard::new();

    for _ in 0..4 {
        view.apply(&mv(Motion::CharRight), &mut clip).expect("move");
    }
    let out = view.apply(&mv(Motion::LineUp), &mut clip).expect("up");
    assert!(out.caret_moved, "Up on the first row moves the caret");
    assert_eq!(view.caret_layout_pos().row.0, 0);
    assert_eq!(
        view.caret_layout_pos().col.0,
        0,
        "caret is at the start of the first line"
    );

    view.apply(&mv(Motion::LineDown), &mut clip).expect("down");
    assert_eq!(
        view.caret_layout_pos().col.0,
        4,
        "Down returns to the goal column"
    );
}

/// Mouse click and drag can select (hit_test wiring; spec §12 M4).
#[test]
fn mouse_click_and_drag_selects() {
    let mut view = view_of("abcdefghij\nklmnop\n");
    let mut clip = MemoryClipboard::new();
    let area = view.viewport().text_area_rect();
    let cw = view.viewport().metrics.char_width;
    let lh = view.viewport().metrics.line_height;

    run(
        &mut view,
        &mut clip,
        &[
            ViewCommand::ClickAt {
                at: ClientPos {
                    x: area.x + 2 * cw,
                    y: area.y,
                },
                select: false,
            },
            ViewCommand::DragTo {
                at: ClientPos {
                    x: area.x + 3 * cw,
                    y: area.y + lh,
                },
            },
        ],
    );
    assert_eq!(view.selected_text().as_deref(), Some("cdefghij\nklm"));
}

/// Double click selects a word, the triple-click equivalent selects a line.
#[test]
fn word_and_line_selection() {
    let mut view = view_of("foo bar baz\nnext\n");
    let mut clip = MemoryClipboard::new();
    let area = view.viewport().text_area_rect();
    let cw = view.viewport().metrics.char_width;

    view.apply(
        &ViewCommand::SelectWordAt {
            at: ClientPos {
                x: area.x + 5 * cw,
                y: area.y,
            },
        },
        &mut clip,
    )
    .expect("word");
    assert_eq!(view.selected_text().as_deref(), Some("bar"));

    view.apply(
        &ViewCommand::SelectLineAt {
            at: ClientPos {
                x: area.x,
                y: area.y,
            },
        },
        &mut clip,
    )
    .expect("line");
    assert_eq!(view.selected_text().as_deref(), Some("foo bar baz\n"));
}

/// Overwrite mode replaces the following character.
#[test]
fn overwrite_mode_replaces_next_char() {
    let mut view = view_of("abcd");
    let mut clip = MemoryClipboard::new();
    run(
        &mut view,
        &mut clip,
        &[
            ViewCommand::ToggleOverwrite,
            ViewCommand::InsertText("X".to_owned()),
        ],
    );
    assert!(view.overwrite());
    assert_eq!(view.document().to_string(), "Xbcd");
}

/// Even in overwrite mode the newline at end of line is not eaten (lines are not joined).
#[test]
fn overwrite_mode_does_not_eat_the_line_break() {
    let mut view = view_of("ab\ncd\n");
    let mut clip = MemoryClipboard::new();
    run(
        &mut view,
        &mut clip,
        &[
            ViewCommand::ToggleOverwrite,
            mv(Motion::LineEnd),
            ViewCommand::InsertText("X".to_owned()),
        ],
    );
    assert_eq!(view.document().to_string(), "abX\ncd\n");
}

/// Moving left at a wrap boundary does not get stuck (returns to the previous row's end).
#[test]
fn char_left_crosses_a_wrap_boundary() {
    let mut view = EditorView::with_document(
        Document::from_text("abcdefgh"),
        LayoutConfig {
            wrap: WrapMode::FixedColumn(4),
            ..LayoutConfig::default()
        },
        FontMetrics::headless(),
        viewport(),
    );
    let mut clip = MemoryClipboard::new();
    assert!(view.snapshot().row_count() > 1, "assumes the line wraps");

    for _ in 0..4 {
        view.apply(&mv(Motion::CharRight), &mut clip)
            .expect("right");
    }
    assert_eq!(view.caret().pos.byte.0, 4, "at the wrap boundary");
    view.apply(&mv(Motion::CharLeft), &mut clip).expect("left");
    assert_eq!(
        view.caret().pos.byte.0,
        3,
        "moving left stops at the wrap boundary"
    );
}

/// Inserting a newline follows the document's line-ending policy (spec §4.3).
#[test]
fn newline_follows_document_policy() {
    let mut view = view_of("a\r\nb\r\n");
    let mut clip = MemoryClipboard::new();
    run(
        &mut view,
        &mut clip,
        &[mv(Motion::LineEnd), ViewCommand::InsertNewline],
    );
    assert_eq!(view.document().to_string(), "a\r\n\r\nb\r\n");
}

/// Scrolling follows when the caret leaves the visible range.
#[test]
fn caret_movement_scrolls_into_view() {
    let text: String = (0..200).map(|i| format!("line {i}\n")).collect();
    let mut view = view_of(&text);
    let mut clip = MemoryClipboard::new();

    assert_eq!(view.viewport().scroll_row, 0);
    view.apply(&mv(Motion::DocEnd), &mut clip).expect("doc end");
    assert!(view.viewport().scroll_row > 0);
    // The caret is within the visible range
    let visible = view.viewport().visible_rows(view.snapshot().row_count());
    let caret_row = view.caret_layout_pos().row;
    assert!(caret_row >= visible.start && caret_row < visible.end);

    view.apply(&mv(Motion::DocStart), &mut clip).expect("start");
    assert_eq!(view.viewport().scroll_row, 0);
}

/// No horizontal scrolling while wrapping (spec §5.2 / E-12).
#[test]
fn wrapped_view_follows_resize_and_disables_horizontal_scroll() {
    let long = "a".repeat(400);
    let mut view = EditorView::with_document(
        Document::from_text(&long),
        LayoutConfig {
            wrap: WrapMode::WindowWidth,
            ..LayoutConfig::default()
        },
        FontMetrics::headless(),
        viewport(),
    );
    let mut clip = MemoryClipboard::new();

    let wide_rows = view.snapshot().row_count();
    view.resize(320, 480);
    let narrow_rows = view.snapshot().row_count();
    assert!(
        narrow_rows > wide_rows,
        "wrapping does not follow the resize: {wide_rows} → {narrow_rows}"
    );

    // Moving to end of line does not scroll horizontally
    view.apply(&mv(Motion::LineEnd), &mut clip).expect("end");
    assert_eq!(view.viewport().scroll_col, 0);
}

/// Wrapping follows the room for text even when the window keeps its size:
/// a new font size, or a gutter that needs another digit.
#[test]
fn wrapped_view_follows_the_font_and_the_gutter_at_the_same_size() {
    let long = "a".repeat(400);
    let mut view = EditorView::with_document(
        Document::from_text(&long),
        LayoutConfig {
            wrap: WrapMode::WindowWidth,
            ..LayoutConfig::default()
        },
        FontMetrics::headless(),
        viewport(),
    );
    let fits = |view: &EditorView| {
        view.snapshot().config().window_columns == view.viewport().visible_column_capacity()
    };
    view.resize(640, 480);
    assert!(fits(&view));

    // Smaller characters: more fit, so the wrap moves out to the edge.
    let mut small = FontMetrics::headless();
    small.char_width = (small.char_width / 2).max(1);
    view.set_metrics(small);
    view.resize(640, 480);
    assert!(fits(&view), "wrap kept the old font's columns");

    // A thousand lines: the gutter grows a digit and the text has less room.
    let mut clip = MemoryClipboard::new();
    view.apply(&mv(Motion::DocEnd), &mut clip).expect("end");
    let before = view.viewport().gutter_width;
    for _ in 0..1000 {
        view.apply(&ViewCommand::InsertNewline, &mut clip)
            .expect("newline");
    }
    view.resize(640, 480);
    assert!(view.viewport().gutter_width > before, "gutter did not grow");
    assert!(fits(&view), "wrap kept the narrow gutter's columns");
}

/// Word-wise movement stops at character-class breaks.
#[test]
fn word_motion_stops_at_class_changes() {
    let mut view = view_of("let 日本語 = 1;");
    let mut clip = MemoryClipboard::new();

    view.apply(&mv(Motion::WordRight), &mut clip).expect("w");
    assert_eq!(view.caret().pos.byte.0, 3); // "let"
    view.apply(&mv(Motion::WordRight), &mut clip).expect("w");
    assert_eq!(view.caret().pos.byte.0, 4 + "日本語".len() as u32);
    view.apply(&mv(Motion::WordLeft), &mut clip).expect("w");
    assert_eq!(view.caret().pos.byte.0, 4);
}

/// Each edit pushes invalidated regions (E-6 wiring).
#[test]
fn edits_produce_invalidation() {
    let mut view = view_of("abc\n");
    let mut clip = MemoryClipboard::new();
    let _ = view.take_invalidation(); // discard what initialization pushed

    view.apply(&ViewCommand::InsertText("X".to_owned()), &mut clip)
        .expect("insert");
    let inv = view.take_invalidation();
    assert!(!inv.is_empty(), "invalidated regions empty after an edit");

    // Nothing is pushed if nothing happens
    view.apply(&ViewCommand::ScrollLines(0), &mut clip)
        .expect("scroll 0");
    assert!(view.take_invalidation().is_empty());
}

/// Even without a usable clipboard, it returns an error and does not panic.
#[test]
fn clipboard_failure_is_reported_as_error() {
    use edicore_view::{ClipboardError, NoClipboard, ViewError};

    let mut view = view_of("abc");
    let mut clip = NoClipboard;
    run(&mut view, &mut clip, &[ViewCommand::SelectAll]);
    let err = view.apply(&ViewCommand::Copy, &mut clip).unwrap_err();
    assert_eq!(err, ViewError::Clipboard(ClipboardError::Unavailable));
    // The document is not broken
    assert_eq!(view.document().to_string(), "abc");
}

/// E-21: the caret cannot be advanced past the truncation point.
///
/// There are no display rows beyond the truncation point, so a caret sitting there could
/// not be drawn anywhere on screen, and the arrow keys would stop working afterwards.
#[test]
fn caret_is_clamped_at_the_render_truncation_point() {
    use edicore_layout::LINE_RENDER_LIMIT;

    let mut text = "x".repeat(LINE_RENDER_LIMIT + 4096);
    text.push('\n');
    text.push_str("next\n");
    let mut view = view_of(&text);

    // End on the huge line must stop at the truncation point, not at the
    // document's own end-of-line.
    run(
        &mut view,
        &mut MemoryClipboard::default(),
        &[mv(Motion::LineEnd)],
    );
    let caret = view.caret();
    assert_eq!(caret.pos.line.0, 0);
    assert_eq!(
        caret.pos.byte.0 as usize, LINE_RENDER_LIMIT,
        "must be clamped at the truncation point"
    );

    // The caret still has a real display row.
    let layout = view.caret_layout_pos();
    assert!(view.snapshot().row(layout.row).is_some());

    // Moving right once more leaves the truncated line entirely rather than
    // crawling through undrawn bytes.
    run(
        &mut view,
        &mut MemoryClipboard::default(),
        &[mv(Motion::CharRight)],
    );
    assert_eq!(view.caret().pos.line.0, 1);
}

#[test]
fn select_range_selects_and_replace_range_undoes_in_one_step() {
    use edicore_text::{ByteOffset, LogicalLine, LogicalPos};
    let pos = |line, byte| LogicalPos {
        line: LogicalLine(line),
        byte: ByteOffset(byte),
    };
    let mut view = EditorView::with_document(
        Document::from_text("alpha\nbeta\ngamma"),
        LayoutConfig::default(),
        FontMetrics::headless(),
        viewport(),
    );
    view.select_range(pos(1, 0), pos(1, 4));
    assert_eq!(view.selected_text().as_deref(), Some("beta"));

    view.replace_range(pos(0, 0), pos(2, 5), "one\ntwo");
    assert_eq!(view.document().to_string(), "one\ntwo");
    let mut clipboard = edicore_view::NoClipboard;
    view.apply(&ViewCommand::Undo, &mut clipboard).unwrap();
    assert_eq!(view.document().to_string(), "alpha\nbeta\ngamma");
}

#[test]
fn scroll_columns_stops_at_the_left_edge() {
    let mut view = EditorView::with_document(
        Document::from_text("long line"),
        LayoutConfig::default(),
        FontMetrics::headless(),
        viewport(),
    );
    assert!(view.scroll_columns(5).scrolled);
    assert_eq!(view.viewport().scroll_col, 5);
    view.scroll_columns(-50);
    assert_eq!(view.viewport().scroll_col, 0);
}

fn at(line: u32, byte: u32) -> LogicalPos {
    LogicalPos {
        line: LogicalLine(line),
        byte: ByteOffset(byte),
    }
}

/// Tab over several selected lines puts a tab at the start of each, keeps their line
/// breaks, selects the whole lines, and one Undo takes it all back.
#[test]
fn tab_indents_every_selected_line_in_one_undo() {
    let mut view = view_of("a\r\nb\nc\n");
    let mut clip = MemoryClipboard::new();
    view.select_range(at(0, 1), at(1, 1));
    run(&mut view, &mut clip, &[ViewCommand::InsertTab]);
    assert_eq!(view.document().to_string(), "\ta\r\n\tb\nc\n");
    assert_eq!(view.selection(), Some((at(0, 0), at(1, 2))));

    run(&mut view, &mut clip, &[ViewCommand::Undo]);
    assert_eq!(view.document().to_string(), "a\r\nb\nc\n");
}

/// A selection ending at the very start of a line (whole lines dragged down) leaves that
/// line alone, and stays ending there.
#[test]
fn a_selection_ending_at_a_line_start_leaves_that_line() {
    let mut view = view_of("a\nb\nc");
    let mut clip = MemoryClipboard::new();
    view.select_range(at(0, 0), at(2, 0));
    run(&mut view, &mut clip, &[ViewCommand::Indent(" ".to_owned())]);
    assert_eq!(view.document().to_string(), " a\n b\nc");
    assert_eq!(view.selection(), Some((at(0, 0), at(2, 0))));
}

/// Half- and full-width spaces indent the same way; within one line a space just replaces
/// the selection.
#[test]
fn spaces_indent_selected_lines_and_replace_within_a_line() {
    let mut view = view_of("ab\ncd");
    let mut clip = MemoryClipboard::new();
    view.select_range(at(1, 2), at(0, 1));
    run(
        &mut view,
        &mut clip,
        &[
            ViewCommand::Indent("\u{3000}".to_owned()),
            ViewCommand::Indent(" ".to_owned()),
        ],
    );
    assert_eq!(view.document().to_string(), " \u{3000}ab\n \u{3000}cd");
    // The caret stays on the side it was on: the start.
    assert_eq!(view.caret().pos, at(0, 0));

    view.select_range(at(1, 4), at(1, 5));
    run(&mut view, &mut clip, &[ViewCommand::Indent(" ".to_owned())]);
    assert_eq!(view.document().to_string(), " \u{3000}ab\n \u{3000} d");
}

/// Shift+Tab removes one leading tab from each selected line; lines without one stay.
#[test]
fn unindent_removes_one_leading_character_per_line() {
    let mut view = view_of("\t\ta\n b\n\tc");
    let mut clip = MemoryClipboard::new();
    view.select_range(at(0, 0), at(2, 2));
    run(
        &mut view,
        &mut clip,
        &[ViewCommand::Unindent("\t".to_owned())],
    );
    assert_eq!(view.document().to_string(), "\ta\n b\nc");

    let mut view = view_of("\u{3000}a\n b\n\tc");
    view.select_range(at(0, 0), at(2, 2));
    run(
        &mut view,
        &mut clip,
        &[ViewCommand::Unindent(" \u{3000}".to_owned())],
    );
    assert_eq!(view.document().to_string(), "a\nb\n\tc");
    run(&mut view, &mut clip, &[ViewCommand::Undo]);
    assert_eq!(view.document().to_string(), "\u{3000}a\n b\n\tc");
}

/// Without a selection, Shift+Tab unindents the caret's line and the caret keeps its place
/// in the text.
#[test]
fn unindent_without_a_selection_works_on_the_caret_line() {
    let mut view = view_of("x\n\tabc");
    let mut clip = MemoryClipboard::new();
    view.select_range(at(1, 3), at(1, 3));
    run(
        &mut view,
        &mut clip,
        &[ViewCommand::Unindent("\t".to_owned())],
    );
    assert_eq!(view.document().to_string(), "x\nabc");
    assert_eq!(view.caret().pos, at(1, 2));
    assert_eq!(view.selection(), None);

    // Nothing to remove: nothing changes, not even the Undo history.
    let outcome = view
        .apply(&ViewCommand::Unindent("\t".to_owned()), &mut clip)
        .unwrap();
    assert!(!outcome.edited);
}

/// Where a click on line `line` lands: on the line numbers, or in the text.
fn line_point(view: &EditorView, line: i32, on_numbers: bool) -> ClientPos {
    let vp = view.viewport();
    let x = if on_numbers { 4 } else { vp.gutter_width + 10 };
    ClientPos {
        x,
        y: vp.ruler_height + line * vp.metrics.line_height + 1,
    }
}

/// A click on a line number selects that whole line; dragging from there selects whole
/// lines either way, and Shift+click extends by whole lines. A click in the text is a
/// plain click again.
#[test]
fn clicking_line_numbers_selects_whole_lines() {
    let mut view = view_of("one\ntwo\nthree\nfour");
    let mut clip = MemoryClipboard::new();

    let at = line_point(&view, 1, true);
    run(
        &mut view,
        &mut clip,
        &[ViewCommand::ClickAt { at, select: false }],
    );
    assert_eq!(view.selected_text().as_deref(), Some("two\n"));

    // Drag down onto the last line (no line break there).
    let at = line_point(&view, 3, true);
    run(&mut view, &mut clip, &[ViewCommand::DragTo { at }]);
    assert_eq!(view.selected_text().as_deref(), Some("two\nthree\nfour"));

    // Drag back above the start: the line clicked first stays in.
    let at = line_point(&view, 0, false);
    run(&mut view, &mut clip, &[ViewCommand::DragTo { at }]);
    assert_eq!(view.selected_text().as_deref(), Some("one\ntwo\n"));
    assert_eq!(view.caret().pos.line, LogicalLine(0));

    // Shift+click on another number extends from the first line.
    let at = line_point(&view, 2, true);
    run(
        &mut view,
        &mut clip,
        &[ViewCommand::ClickAt { at, select: true }],
    );
    assert_eq!(view.selected_text().as_deref(), Some("two\nthree\n"));

    // A click in the text puts the caret there, and a drag selects characters again.
    let at = line_point(&view, 0, false);
    run(
        &mut view,
        &mut clip,
        &[ViewCommand::ClickAt { at, select: false }],
    );
    assert!(view.selection().is_none());
    let at = line_point(&view, 1, false);
    run(&mut view, &mut clip, &[ViewCommand::DragTo { at }]);
    let text = view.selected_text().unwrap_or_default();
    assert!(!text.ends_with('\n'), "{text:?}");
}

/// One whole line selected (a click on its line number, or its text from start to end) is
/// indented by a space or Tab like several lines are; part of a line is still replaced.
#[test]
fn a_whole_line_selected_by_its_number_is_indented() {
    let mut view = view_of("one\ntwo\nthree");
    let mut clip = MemoryClipboard::new();

    let point = line_point(&view, 1, true);
    run(
        &mut view,
        &mut clip,
        &[ViewCommand::ClickAt {
            at: point,
            select: false,
        }],
    );
    assert!(view.selection_spans_lines());
    run(&mut view, &mut clip, &[ViewCommand::Indent(" ".to_owned())]);
    assert_eq!(view.document().to_string(), "one\n two\nthree");
    // Still the whole line, so another space indents again, and Tab too.
    assert_eq!(view.selected_text().as_deref(), Some(" two\n"));
    run(
        &mut view,
        &mut clip,
        &[
            ViewCommand::Indent("\u{3000}".to_owned()),
            ViewCommand::InsertTab,
        ],
    );
    assert_eq!(view.document().to_string(), "one\n\t\u{3000} two\nthree");
    run(
        &mut view,
        &mut clip,
        &[ViewCommand::Unindent("\t".to_owned())],
    );
    assert_eq!(view.document().to_string(), "one\n\u{3000} two\nthree");
    run(&mut view, &mut clip, &[ViewCommand::Undo]);
    assert_eq!(view.document().to_string(), "one\n\t\u{3000} two\nthree");

    // The last line has no line break: its number selects up to its end.
    let point = line_point(&view, 2, true);
    run(
        &mut view,
        &mut clip,
        &[ViewCommand::ClickAt {
            at: point,
            select: false,
        }],
    );
    run(&mut view, &mut clip, &[ViewCommand::Indent(" ".to_owned())]);
    assert_eq!(view.document().to_string(), "one\n\t\u{3000} two\n three");

    // The text of a line from start to end, without its break, counts as the whole line.
    view.select_range(at(0, 0), at(0, 3));
    run(&mut view, &mut clip, &[ViewCommand::Indent(" ".to_owned())]);
    assert_eq!(view.document().to_string(), " one\n\t\u{3000} two\n three");

    // Part of a line, or nothing selected: a space is just typed.
    view.select_range(at(0, 1), at(0, 3));
    assert!(!view.selection_spans_lines());
    run(&mut view, &mut clip, &[ViewCommand::Indent(" ".to_owned())]);
    assert_eq!(view.document().to_string(), "  e\n\t\u{3000} two\n three");
    view.select_range(at(0, 0), at(0, 0));
    assert!(!view.selection_spans_lines());
}
