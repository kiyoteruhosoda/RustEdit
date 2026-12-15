//! Part of `one_app`: text editing, IME composition, file dialogs, preview tabs and the
//! workspace sidebar.

use super::*;

fn at(line: u32, byte: u32) -> LogicalPos {
    LogicalPos {
        line: LogicalLine(line),
        byte: ByteOffset(byte),
    }
}

#[test]
fn tab_and_space_indent_selected_lines_and_shift_takes_them_off() {
    let mut app = App::new();
    app.text().replace_all_text("one\r\ntwo\nthree");
    app.text().select(at(0, 1), at(1, 1));
    app.frame();
    let text = |app: &mut App| app.text().view().document().to_string();

    app.press(Key::Tab, Modifiers::NONE);
    assert_eq!(text(&mut app), "\tone\r\n\ttwo\nthree");
    app.press(Key::Tab, Modifiers::SHIFT);
    assert_eq!(text(&mut app), "one\r\ntwo\nthree");

    // Half- and full-width spaces, as typed or committed by the IME.
    app.type_text(" ");
    app.type_text("\u{3000}");
    assert_eq!(text(&mut app), "\u{3000} one\r\n\u{3000} two\nthree");

    // Shift+Space also types a space; it must not land anywhere.
    app.frame_with(
        vec![
            Event::Key {
                key: Key::Space,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::SHIFT,
            },
            Event::Text(" ".to_string()),
        ],
        Modifiers::SHIFT,
    );
    assert_eq!(text(&mut app), " one\r\n two\nthree");
    app.press(Key::Z, Modifiers::COMMAND);
    assert_eq!(text(&mut app), "\u{3000} one\r\n\u{3000} two\nthree");
}

/// One whole line selected, as a click on its line number does, takes a space at its start
/// like several lines do, and Shift+Space takes it off again.
#[test]
fn a_space_on_one_whole_line_indents_it() {
    let mut app = App::new();
    app.text().replace_all_text("one\ntwo\nthree");
    app.text().select(at(1, 0), at(2, 0));
    app.frame();
    let text = |app: &mut App| app.text().view().document().to_string();

    app.type_text(" ");
    app.type_text("\u{3000}");
    assert_eq!(text(&mut app), "one\n\u{3000} two\nthree");
    app.frame_with(
        vec![
            Event::Key {
                key: Key::Space,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::SHIFT,
            },
            Event::Text(" ".to_string()),
        ],
        Modifiers::SHIFT,
    );
    assert_eq!(text(&mut app), "one\n two\nthree");
}

/// The open dialog offers all files first, then text files and logs; a text document saves
/// as a text file by default.
#[test]
fn file_dialogs_offer_text_files() {
    let mut app = App::new();
    let names: Vec<String> = app
        .shell
        .open_filters()
        .iter()
        .map(desk_shell::FileType::display_name)
        .collect();
    assert_eq!(
        names,
        [
            "All files (*.*)",
            "Text files (*.txt)",
            "Log files (*.log)",
            "RustLogView project (*.rlvp)",
        ]
    );
    let own: Vec<String> = desk_shell::DocumentView::file_types(app.text())
        .iter()
        .map(desk_shell::FileType::display_name)
        .collect();
    assert_eq!(own, ["Text files (*.txt)"]);
}

#[test]
fn a_space_within_one_line_replaces_the_selection() {
    let mut app = App::new();
    app.text().replace_all_text("one two");
    app.text().select(at(0, 3), at(0, 4));
    app.frame();
    app.type_text("\u{3000}");
    assert_eq!(app.text().view().document().to_string(), "one\u{3000}two");
}

#[test]
fn an_untitled_tab_typed_in_and_emptied_again_is_not_unsaved() {
    let mut app = App::new();
    app.frame();
    app.type_text("a");
    assert!(app.text().is_dirty());
    app.press(Key::Backspace, Modifiers::NONE);
    // Nothing to ask about on closing, so Restart to update goes ahead.
    assert!(!app.text().is_dirty());
}

fn preedit(text: &str) -> Event {
    Event::Ime(egui::ImeEvent::Preedit {
        text: text.to_string(),
        active_range_chars: None,
    })
}

fn ime_commit(text: &str) -> Event {
    Event::Ime(egui::ImeEvent::Commit(text.to_string()))
}

/// A click while the IME is composing commits the composition where it was typed, not where
/// the click puts the caret; the IME committing the same text afterwards is not typed again.
#[test]
fn a_click_commits_the_composition_where_it_was_typed() {
    let mut app = App::new();
    app.text().replace_all_text("abc\ndef");
    app.text().select(at(0, 1), at(0, 1));
    app.frame();
    app.frame_with(vec![preedit("日本")], Modifiers::NONE);
    assert_eq!(app.text().preedit(), "日本");

    let inside = pos2(600.0, 400.0);
    app.frame_with(vec![Event::PointerMoved(inside)], Modifiers::NONE);
    app.frame_with(vec![pointer_button(inside, true)], Modifiers::NONE);
    app.frame_with(vec![pointer_button(inside, false)], Modifiers::NONE);
    let text = |app: &mut App| app.text().view().document().to_string();
    assert_eq!(text(&mut app), "a日本bc\ndef");
    assert_eq!(app.text().preedit(), "");

    app.frame_with(vec![ime_commit("日本")], Modifiers::NONE);
    assert_eq!(text(&mut app), "a日本bc\ndef");

    // A new composition after that is typed as usual, at the caret.
    app.text().select(at(1, 0), at(1, 0));
    app.frame();
    app.frame_with(vec![preedit("語"), ime_commit("語")], Modifiers::NONE);
    assert_eq!(text(&mut app), "a日本bc\n語def");
}

/// Leaving the window or the tab while composing commits the composition in that document.
#[test]
fn leaving_the_window_or_tab_commits_the_composition() {
    let mut app = App::new();
    app.text().replace_all_text("abc");
    app.text().select(at(0, 3), at(0, 3));
    app.frame();
    app.frame_with(vec![preedit("窓")], Modifiers::NONE);
    // Another window in front: egui reads that from the input's `focused`.
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 800.0))),
        focused: false,
        events: vec![Event::WindowFocused(false)],
        ..RawInput::default()
    };
    let shell = &mut app.shell;
    app.ctx
        .run_ui(input, |ui| shell.frame(ui))
        .drop_without_applying_deltas();
    assert_eq!(app.text().view().document().to_string(), "abc窓");
    assert_eq!(app.text().preedit(), "");
    app.frame();

    let first = app.write("first.txt", "one");
    let second = app.write("second.txt", "two");
    app.open(&first);
    app.open(&second);
    app.frame();
    app.text().select(at(0, 0), at(0, 0));
    app.frame();
    app.frame_with(vec![preedit("札")], Modifiers::NONE);
    app.press(Key::Tab, Modifiers::COMMAND);
    app.frame();
    app.frame();
    assert_ne!(app.shell.active_title().as_deref(), Some("second.txt"));
    // What was composed stays in the tab it was typed in, not the one now in front.
    let front = app.text().view().document().to_string();
    assert!(!front.contains('札'), "{front}");
    for _ in 0..4 {
        if app.shell.active_title().as_deref() == Some("second.txt") {
            break;
        }
        app.press(Key::Tab, Modifiers::COMMAND);
    }
    assert_eq!(app.text().view().document().to_string(), "札two");
    assert_eq!(app.text().preedit(), "");
}

#[test]
fn open_and_save_as_start_in_the_active_tabs_folder() {
    let mut app = App::new();
    // A blank page has no folder: the system picks.
    assert_eq!(app.shell.open_dialog_dir(), None);

    let first_dir = app.dir.path().join("first");
    let second_dir = app.dir.path().join("second");
    std::fs::create_dir_all(&first_dir).unwrap();
    std::fs::create_dir_all(&second_dir).unwrap();
    let first = first_dir.join("a.txt");
    let second = second_dir.join("b.txt");
    std::fs::write(&first, "a").unwrap();
    std::fs::write(&second, "b").unwrap();

    app.open(&first);
    assert_eq!(app.shell.open_dialog_dir(), Some(first_dir.clone()));
    app.open(&second);
    assert_eq!(app.shell.open_dialog_dir(), Some(second_dir));

    // Back on the first tab, the dialog follows it.
    let ctx = app.ctx.clone();
    app.shell.run_command("shell.close_tab", &ctx);
    app.frame();
    assert_eq!(app.shell.active_title().as_deref(), Some("a.txt"));
    assert_eq!(app.shell.open_dialog_dir(), Some(first_dir));
}

impl App {
    /// As a single click on the file in the sidebar's tree.
    fn preview(&mut self, path: &Path) {
        self.shell.request_preview(path.to_path_buf());
        self.until("the preview", |shell| {
            shell.active_title().as_deref() == path.file_name().and_then(|n| n.to_str())
                && shell.pending_count() == 0
        });
    }
}

#[test]
fn a_preview_tab_gives_way_to_the_next_preview() {
    let mut app = App::new();
    let a = app.write("a.txt", "a\n");
    let b = app.write("b.txt", "b\n");
    app.preview(&a);
    // It took the blank page's place, as any first file does.
    assert_eq!(app.shell.tab_titles(0), ["a.txt"]);
    assert_eq!(app.shell.preview_tab_index(), Some(0));

    app.preview(&b);
    assert_eq!(app.shell.tab_titles(0), ["b.txt"]);
    assert_eq!(app.shell.preview_tab_index(), Some(0));
}

#[test]
fn an_edited_preview_keeps_its_tab() {
    let mut app = App::new();
    let a = app.write("a.txt", "a\n");
    let b = app.write("b.txt", "b\n");
    app.preview(&a);
    app.frame();
    app.type_text("x");
    app.frame();
    assert_eq!(app.shell.preview_tab_index(), None);

    app.preview(&b);
    assert_eq!(app.shell.tab_titles(0), ["a.txt", "b.txt"]);
    assert_eq!(app.shell.preview_tab_index(), Some(1));
    // Undoing the edit does not make it a preview again.
    let ctx = app.ctx.clone();
    app.shell.run_command("shell.prev_tab", &ctx);
    app.press(Key::Z, Modifiers::COMMAND);
    assert!(!app.text().is_dirty());
    assert_eq!(app.shell.preview_tab_index(), Some(1));
}

#[test]
fn a_file_opened_the_usual_way_or_kept_by_double_click_is_not_taken_over() {
    let mut app = App::new();
    let [a, b, c, d, e] =
        ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"].map(|n| app.write(n, "text\n"));
    app.open(&a);
    app.preview(&b);
    assert_eq!(app.shell.tab_titles(0), ["a.txt", "b.txt"]);
    app.preview(&c);
    assert_eq!(app.shell.tab_titles(0), ["a.txt", "c.txt"]);

    // A double click on its tab keeps it.
    app.shell.pin_preview();
    app.preview(&d);
    assert_eq!(app.shell.tab_titles(0), ["a.txt", "c.txt", "d.txt"]);

    // So does opening the previewed file the usual way (a double click in
    // the tree).
    app.open(&d);
    assert_eq!(app.shell.preview_tab_index(), None);
    app.preview(&e);
    assert_eq!(
        app.shell.tab_titles(0),
        ["a.txt", "c.txt", "d.txt", "e.txt"]
    );
}

#[test]
fn previewing_a_file_already_open_shows_its_tab() {
    let mut app = App::new();
    let a = app.write("a.txt", "a\n");
    let b = app.write("b.txt", "b\n");
    app.open(&a);
    app.open(&b);
    app.preview(&a);
    assert_eq!(app.shell.tab_titles(0), ["a.txt", "b.txt"]);
    assert_eq!(app.shell.preview_tab_index(), None);
}

#[test]
fn the_sidebar_shows_while_a_workspace_is_open() {
    let app = App::new();
    assert!(!app.shell.sidebar_shown());

    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("work");
    std::fs::create_dir_all(folder.join("notes")).unwrap();
    std::fs::write(folder.join("notes/today.txt"), "today\n").unwrap();
    let file = folder.join("work.rews");
    std::fs::write(&file, r#"{"version":1,"tabs":[]}"#).unwrap();
    let mut settings = desk_shell::settings::Settings::default();
    settings
        .plugin_state
        .insert("workspace".into(), serde_json::json!({ "active": file }));
    let mut app = App::in_dir(dir, Some(settings));
    app.frame();
    assert!(app.shell.sidebar_shown());

    // Opening a file deep in the folder draws the tree opened down to it.
    app.open(&folder.join("notes/today.txt"));
    app.frame();

    app.press(Key::E, Modifiers::COMMAND | Modifiers::SHIFT);
    assert!(!app.shell.sidebar_shown());
    app.press(Key::E, Modifiers::COMMAND | Modifiers::SHIFT);
    assert!(app.shell.sidebar_shown());
}

#[test]
fn a_renamed_file_keeps_its_tab_and_unsaved_text() {
    let mut app = App::new();
    let a = app.write("a.txt", "a\n");
    app.open(&a);
    app.frame();
    app.type_text("x");
    let b = app.dir.path().join("b.txt");
    std::fs::rename(&a, &b).unwrap();
    app.shell.request(Action::Renamed {
        from: a.clone(),
        to: b.clone(),
    });
    app.frame();
    app.frame();
    assert_eq!(app.shell.tab_titles(0), ["b.txt"]);
    assert_eq!(app.text().path(), Some(b.as_path()));
    assert!(app.text().is_dirty());

    app.press(Key::S, Modifiers::COMMAND);
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "xa\n");
    assert!(!a.exists());
}

#[test]
fn files_in_a_renamed_folder_follow_it() {
    let mut app = App::new();
    let old = app.dir.path().join("old");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("a.txt"), "a\n").unwrap();
    app.open(&old.join("a.txt"));
    let new = app.dir.path().join("new");
    std::fs::rename(&old, &new).unwrap();
    app.shell.request(Action::Renamed {
        from: old,
        to: new.clone(),
    });
    app.frame();
    app.frame();
    assert_eq!(app.text().path(), Some(new.join("a.txt").as_path()));
}

#[test]
fn deleting_a_file_closes_its_tab_unless_it_has_unsaved_changes() {
    let mut app = App::new();
    let a = app.write("a.txt", "a\n");
    let b = app.write("b.txt", "b\n");
    app.open(&a);
    app.open(&b);
    app.frame();
    app.type_text("x");
    for path in [&a, &b] {
        std::fs::remove_file(path).unwrap();
        app.shell.request(Action::Deleted(path.clone()));
    }
    app.frame();
    app.frame();
    assert_eq!(app.shell.tab_titles(0), ["b.txt"]);
    assert!(app.text().is_dirty());
}

#[test]
fn open_in_new_window_moves_an_open_tab_out_or_loads_the_file_there() {
    let mut app = App::new();
    let a = app.write("a.txt", "a\n");
    let b = app.write("b.txt", "b\n");
    let c = app.write("c.txt", "c\n");
    app.open(&a);
    app.open(&b);

    app.shell.request(Action::OpenPathInNewWindow(a.clone()));
    app.until("a second window", |shell| shell.window_count() == 2);
    assert_eq!(app.shell.tab_titles(0), ["b.txt"]);
    assert_eq!(app.shell.tab_titles(1), ["a.txt"]);

    app.shell.request(Action::OpenPathInNewWindow(c.clone()));
    app.until("a third window", |shell| shell.window_count() == 3);
    assert_eq!(app.shell.tab_titles(2), ["c.txt"]);

    // Alone in its window already: no other window opens.
    app.shell.request(Action::OpenPathInNewWindow(c));
    app.frame();
    app.frame();
    assert_eq!(app.shell.window_count(), 3);
}

/// A key press as a Japanese keyboard sends it: `key` is what it types, `physical` where it is.
fn press_at(app: &mut App, key: Key, physical: Key, modifiers: Modifiers) {
    app.frame_with(
        vec![Event::Key {
            key,
            physical_key: Some(physical),
            pressed: true,
            repeat: false,
            modifiers,
        }],
        modifiers,
    );
}

/// Excel's keys: Ctrl+; puts in the date, Ctrl+Shift+; the time, in place of the selection.
/// On a Japanese keyboard Shift+; types `+`, which must not zoom the window instead.
#[test]
fn ctrl_semicolon_puts_in_the_date_and_with_shift_the_time() {
    let mut app = App::new();
    app.text().replace_all_text("at ");
    app.text().select(at(0, 3), at(0, 3));
    app.frame();
    let text = |app: &mut App| app.text().view().document().to_string();

    press_at(&mut app, Key::Semicolon, Key::Semicolon, Modifiers::COMMAND);
    let date = text(&mut app);
    let date = date.strip_prefix("at ").expect("after the text");
    let digits = |s: &str| s.chars().all(|c| c.is_ascii_digit());
    let parts: Vec<&str> = date.split('/').collect();
    assert_eq!(parts.len(), 3, "{date:?} is not year/month/day");
    assert!(
        parts[0].len() == 4 && parts[1].len() == 2 && parts[2].len() == 2,
        "{date:?}"
    );
    assert!(parts.iter().all(|p| digits(p)), "{date:?}");

    app.type_text(" ");
    let zoom = app.ctx.zoom_factor();
    let ctrl_shift = Modifiers::COMMAND.plus(Modifiers::SHIFT);
    press_at(&mut app, Key::Plus, Key::Semicolon, ctrl_shift);
    let all = text(&mut app);
    let time = all.rsplit(' ').next().unwrap_or_default();
    let (hour, minute) = time.split_once(':').expect("the time has a colon");
    assert!(
        hour.len() == 2 && minute.len() == 2 && digits(hour) && digits(minute),
        "{all:?}"
    );
    assert!(hour < "24" && minute < "60", "{all:?}");
    assert!(
        (app.ctx.zoom_factor() - zoom).abs() < f32::EPSILON,
        "Ctrl+Shift+; zoomed"
    );

    // A US keyboard: Shift+; types `:`.
    app.press(Key::A, Modifiers::COMMAND);
    press_at(&mut app, Key::Colon, Key::Semicolon, ctrl_shift);
    assert_eq!(text(&mut app).len(), 5, "the time replaces the selection");

    // Both are one undo step each.
    app.press(Key::Z, Modifiers::COMMAND);
    assert_eq!(text(&mut app), all);
}
