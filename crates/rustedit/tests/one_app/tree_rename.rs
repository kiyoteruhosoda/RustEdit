//! Part of `one_app`: renaming in the workspace tree, with the mouse and the
//! keyboard, while a tab shows the file.

use super::*;

/// Where `text` was painted in the last frame, left of `right`: a row of the
/// tree or an item of its menu, rather than a tab of the same name.
fn painted_at(app: &mut App, text: &str, right: f32) -> Option<egui::Pos2> {
    fn find(shape: &egui::Shape, text: &str, right: f32) -> Option<egui::Pos2> {
        match shape {
            egui::Shape::Text(t) if t.galley.text() == text => {
                let at = t.pos + t.galley.rect.center().to_vec2();
                (at.x < right).then_some(at)
            }
            egui::Shape::Vec(inner) => inner.iter().find_map(|s| find(s, text, right)),
            _ => None,
        }
    }
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 800.0))),
        ..RawInput::default()
    };
    let shell = &mut app.shell;
    let output = app.ctx.run_ui(input, |ui| shell.frame(ui));
    // The tabs are above the tree.
    let tabs = app.shell.tab_rects().first().map_or(0.0, |r| r.bottom());
    let found = output
        .shapes
        .iter()
        .filter_map(|s| find(&s.shape, text, right))
        .find(|at| at.y > tabs);
    output.drop_without_applying_deltas();
    found
}

fn click(app: &mut App, pos: egui::Pos2, button: egui::PointerButton) {
    let event = |pressed| Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: Modifiers::NONE,
    };
    app.frame_with(vec![Event::PointerMoved(pos)], Modifiers::NONE);
    app.frame_with(vec![event(true)], Modifiers::NONE);
    app.frame_with(vec![event(false)], Modifiers::NONE);
    // The menu takes a few frames to size itself and show.
    for _ in 0..3 {
        app.frame();
    }
}

/// An app with a workspace open that holds `a.txt` and `b.txt`.
fn app_with_workspace() -> (App, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("work");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("a.txt"), "a\n").unwrap();
    std::fs::write(folder.join("b.txt"), "b\n").unwrap();
    let file = folder.join("work.rews");
    std::fs::write(&file, r#"{"version":1,"tabs":[]}"#).unwrap();
    let mut settings = desk_shell::settings::Settings::default();
    settings
        .plugin_state
        .insert("workspace".into(), serde_json::json!({ "active": file }));
    (App::in_dir(dir, Some(settings)), folder)
}

/// Right click on the row `name`, Rename…, and type `new` over the name.
fn type_new_name(app: &mut App, name: &str, new: &str) {
    let row = painted_at(app, name, 240.0).expect("the row");
    click(app, row, egui::PointerButton::Secondary);
    let item = painted_at(app, "Rename…", 600.0).expect("the menu item");
    click(app, item, egui::PointerButton::Primary);
    app.type_text(new);
}

#[test]
fn renaming_from_the_menu_takes_the_tab_along() {
    let (mut app, folder) = app_with_workspace();
    app.open(&folder.join("b.txt"));
    app.frame();
    type_new_name(&mut app, "b.txt", "memo");
    app.press(Key::Enter, Modifiers::NONE);
    app.frame();
    assert!(folder.join("memo.txt").exists());
    assert!(!folder.join("b.txt").exists());
    assert_eq!(app.shell.tab_titles(0), ["memo.txt"]);
    // The keys went to the name, not into the text.
    assert_eq!(app.text().view().document().to_string(), "b\n");
    assert!(!app.text().is_dirty());
}

#[test]
fn renaming_by_clicking_another_row_takes_the_tab_along() {
    let (mut app, folder) = app_with_workspace();
    app.open(&folder.join("b.txt"));
    app.frame();
    type_new_name(&mut app, "b.txt", "memo");
    let row = painted_at(&mut app, "a.txt", 240.0).expect("the other row");
    click(&mut app, row, egui::PointerButton::Primary);
    app.until("the other file", |shell| {
        shell.active_title().as_deref() == Some("a.txt")
    });
    assert_eq!(app.shell.tab_titles(0), ["memo.txt", "a.txt"]);
}

#[test]
fn renaming_an_untitled_tabs_file_names_the_tab() {
    let (mut app, folder) = app_with_workspace();
    app.type_text("draft");
    app.until("the kept file", |_| folder.join("draft.txt").exists());
    // The tree reads the folder again every two seconds.
    let deadline = Instant::now() + Duration::from_secs(30);
    while painted_at(&mut app, "draft.txt", 240.0).is_none() {
        assert!(Instant::now() < deadline, "the row never showed");
        std::thread::sleep(Duration::from_millis(20));
    }
    type_new_name(&mut app, "draft.txt", "memo");
    app.press(Key::Enter, Modifiers::NONE);
    app.until("the tab's new name", |shell| {
        shell.tab_titles(0) == ["memo.txt"]
    });
    assert!(!app.text().is_dirty());
    assert!(!folder.join("draft.txt").exists());
}
