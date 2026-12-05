use super::*;

#[test]
fn the_scrollbar_thumb_shows_how_much_of_the_widest_line_is_in_view() {
    // A quarter of the width showing, scrolled to the start and the end.
    let (left, width, content) = hbar_thumb(400.0, 400, 100, 0);
    assert_eq!((left, width, content), (0.0, 100.0, 400));
    let (left, width, _) = hbar_thumb(400.0, 400, 100, 300);
    assert_eq!((left, width), (300.0, 100.0));
    // A very long line: the thumb stays big enough to grab.
    let (_, width, _) = hbar_thumb(400.0, 100_000, 100, 0);
    assert_eq!(width, MIN_THUMB);
    // Scrolled further than the widest line (it got shorter): the thumb
    // sits at the end rather than off the track.
    let (left, width, content) = hbar_thumb(400.0, 150, 100, 200);
    assert_eq!(content, 300);
    assert!(left + width <= 400.0 + 0.01);
}

#[test]
fn a_drag_past_the_edge_scrolls_that_way_faster_further_out() {
    // Inside the text: still.
    assert_eq!(edge_scroll_speed(50.0, 0.0, 100.0, 10.0), 0.0);
    assert_eq!(edge_scroll_speed(0.0, 0.0, 100.0, 10.0), 0.0);
    // Out below or right: forward; above or left: back.
    let near = edge_scroll_speed(101.0, 0.0, 100.0, 10.0);
    let far = edge_scroll_speed(200.0, 0.0, 100.0, 10.0);
    assert!(near > 0.0 && far > near);
    assert!(edge_scroll_speed(-30.0, 0.0, 100.0, 10.0) < 0.0);
    // Never beyond a cap, however far.
    assert!(edge_scroll_speed(1.0e6, 0.0, 100.0, 10.0) <= 400.0);
}

#[test]
fn dragging_the_thumb_moves_the_text_in_step() {
    // 300 points of travel for 300 columns of room: a column a point.
    assert_eq!(hbar_column_for(30.0, 400.0, 100.0, 400, 100, 0), 30);
    assert_eq!(hbar_column_for(-30.0, 400.0, 100.0, 400, 100, 10), 0);
    // Never past the end, however far the pointer goes.
    assert_eq!(hbar_column_for(5000.0, 400.0, 100.0, 400, 100, 0), 300);
}

#[test]
fn the_code_of_a_character_shows_its_bytes_in_japanese_encodings() {
    assert_eq!(code_label('a', TextEncoding::Utf8), "U+0061");
    assert_eq!(code_label('あ', TextEncoding::ShiftJis), "U+3042 (82A0)");
    assert_eq!(code_label('\u{3000}', TextEncoding::EucJp), "U+3000 (A1A1)");
    assert_eq!(
        code_label('😀', TextEncoding::ShiftJis),
        "U+1F600 (not in Shift_JIS)"
    );
}

#[test]
fn reopening_reads_the_file_again_in_the_chosen_encoding() {
    let dir = std::env::temp_dir().join(format!("rustedit-reopen-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.txt");
    std::fs::write(
        &path,
        encoding::encode("日本語", TextEncoding::ShiftJis).unwrap(),
    )
    .unwrap();
    let loaded = load_file(&path).unwrap();
    let mut doc = TextDocument::from_loaded(loaded, crate::shared::EditShared::new());

    doc.reopen_with(TextEncoding::EucJp).unwrap();
    assert_eq!(doc.encoding(), TextEncoding::EucJp);
    doc.reopen_with(TextEncoding::ShiftJis).unwrap();
    assert_eq!(doc.view.document().to_string(), "日本語");
    assert!(!doc.is_dirty());

    // Unsaved changes are not thrown away by a reopen.
    doc.save_with(TextEncoding::Utf8);
    assert!(doc.is_dirty());
    assert!(doc.reopen_with(TextEncoding::ShiftJis).is_err());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn saving_writes_atomically_and_keeps_the_encoding() {
    let dir = std::env::temp_dir().join(format!("rustedit-doc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sjis.txt");
    let original = encoding::encode("日本語\r\n", TextEncoding::ShiftJis).unwrap();
    std::fs::write(&path, &original).unwrap();

    let shared = crate::shared::EditShared::new();
    let loaded = load_file(&path).unwrap();
    assert_eq!(loaded.encoding, TextEncoding::ShiftJis);
    let mut doc = TextDocument::from_loaded(loaded, shared);
    assert!(!doc.is_dirty());

    doc.exec(&ViewCommand::InsertText("追記".to_string()));
    assert!(doc.is_dirty());
    doc.save(None).unwrap();
    assert!(!doc.is_dirty());

    let bytes = std::fs::read(&path).unwrap();
    let decoded = encoding::decode(&bytes);
    assert_eq!(decoded.encoding, TextEncoding::ShiftJis);
    assert_eq!(decoded.text, "追記日本語\r\n");
    // Nothing left behind beside it.
    let names: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
    assert_eq!(names.len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_failed_save_leaves_the_file_and_the_dirty_mark_alone() {
    let dir = std::env::temp_dir().join(format!("rustedit-fail-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.txt");
    let original = encoding::encode("あ", TextEncoding::ShiftJis).unwrap();
    std::fs::write(&path, &original).unwrap();
    let mut doc =
        TextDocument::from_loaded(load_file(&path).unwrap(), crate::shared::EditShared::new());
    doc.exec(&ViewCommand::InsertText("😀".to_string()));
    let error = doc.save(None).unwrap_err();
    assert!(error.contains('😀'), "{error}");
    assert!(doc.is_dirty());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_ime_is_placed_on_the_caret_line_not_the_whole_editor() {
    let editor = egui::Rect::from_min_size(egui::pos2(0.0, 50.0), egui::vec2(1000.0, 700.0));
    let metrics = FontMetrics {
        line_height: 20,
        char_width: 7,
        baseline: 15,
        dpi: 96,
    };
    let ime = ime_area(editor, egui::vec2(140.0, 200.0), metrics);
    assert_eq!(ime.rect.min, egui::pos2(140.0, 250.0));
    assert_eq!(ime.rect.height(), 20.0);
    assert!(ime.rect.width() < 20.0);
    assert_eq!(ime.rect, ime.cursor_rect);
}

#[test]
fn line_endings_convert_both_ways_and_leave_other_breaks() {
    let mixed = "a\r\nb\nc\rd\u{0C}e";
    assert_eq!(
        convert_line_endings(mixed, LineEndingPolicy::Lf),
        "a\nb\nc\nd\u{0C}e"
    );
    assert_eq!(
        convert_line_endings(mixed, LineEndingPolicy::Crlf),
        "a\r\nb\r\nc\r\nd\u{0C}e"
    );
    assert_eq!(convert_line_endings("", LineEndingPolicy::Crlf), "");
}

#[test]
fn converting_line_endings_is_one_undo_and_sets_new_lines() {
    let mut doc = TextDocument::from_text("t", "one\ntwo\n", crate::shared::EditShared::new());
    doc.convert_line_endings(LineEndingPolicy::Crlf);
    assert_eq!(doc.view().document().to_string(), "one\r\ntwo\r\n");
    assert_eq!(doc.view().document().line_endings(), LineEndingPolicy::Crlf);
    // Enter now inserts the new kind.
    doc.exec(&ViewCommand::Move {
        motion: edicore_view::Motion::DocEnd,
        select: false,
    });
    doc.exec(&ViewCommand::InsertText("three".into()));
    doc.exec(&ViewCommand::InsertNewline);
    assert!(doc.view().document().to_string().ends_with("three\r\n"));
    doc.exec(&ViewCommand::Undo);
    doc.exec(&ViewCommand::Undo);
    doc.exec(&ViewCommand::Undo);
    assert_eq!(doc.view().document().to_string(), "one\ntwo\n");
}

#[test]
fn the_font_is_sized_so_columns_are_whole_pixels() {
    // Consolas: 0.5498 em.
    let (cell, size) = grid_font_size(14.0, |s| s * 0.5498);
    assert_eq!(cell, 8.0);
    assert!((size * 0.5498 - 8.0).abs() < 1e-3);
    // Iosevka: half an em, already whole at 14.
    assert_eq!(grid_font_size(14.0, |s| s * 0.5), (7.0, 14.0));
    // No usable metrics: fall back instead of dividing by zero.
    assert_eq!(grid_font_size(14.0, |_| 0.0), (7.0, 14.0));
}

#[test]
fn replacing_everything_undoes_in_one_step() {
    let mut doc = TextDocument::from_text("t", "one\ntwo\n", crate::shared::EditShared::new());
    doc.replace_all_text("x");
    assert_eq!(doc.view().document().to_string(), "x");
    doc.exec(&ViewCommand::Undo);
    assert_eq!(doc.view().document().to_string(), "one\ntwo\n");
}
