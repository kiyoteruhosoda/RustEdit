use super::*;
use crate::shared::EditShared;
use desk_shell::Actions;

fn plugin_on(root: &Path) -> GrepPlugin {
    let mut plugin = GrepPlugin::new(EditShared::new());
    plugin.folder = root.to_string_lossy().to_string();
    plugin
}

/// Run the search the panel holds to the end.
fn finish(plugin: &mut GrepPlugin) {
    plugin.start();
    let deadline = Instant::now() + Duration::from_secs(10);
    while plugin.is_running() {
        assert!(Instant::now() < deadline, "the search did not finish");
        plugin.poll();
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_search_from_the_panel_finds_lines_and_writes_them_as_text() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::write(root.join("a.txt"), "one\n  two needle\n").unwrap();
    std::fs::write(root.join("sub/b.md"), "needle\n").unwrap();
    std::fs::write(root.join("c.rs"), "needle\n").unwrap();
    let mut plugin = plugin_on(root);
    plugin.query = "needle".to_string();
    plugin.include = "txt md".to_string();
    finish(&mut plugin);
    assert_eq!(plugin.error, None);
    assert_eq!(plugin.results.len(), 2);
    assert_eq!(plugin.counts.matches, 2);
    let text = plugin.results_text();
    assert!(text.starts_with("Find in files: needle\n"), "{text}");
    assert!(text.contains("2 matches in 2 files"), "{text}");
    let a = format!("{}(2,7):   two needle\n", root.join("a.txt").display());
    assert!(text.contains(&a), "{text}");
    assert!(!text.contains("c.rs"), "{text}");
    // Remembered, for the history menu.
    assert_eq!(plugin.history, ["needle"]);
    assert_eq!(plugin.include_history, ["txt md"]);
}

#[test]
fn the_panel_says_what_is_wrong_before_searching() {
    let dir = tempfile::tempdir().unwrap();
    let mut plugin = plugin_on(dir.path());
    plugin.start();
    assert_eq!(plugin.error.as_deref(), Some("Type what to find."));
    plugin.query = "(".to_string();
    plugin.options.regex = true;
    plugin.start();
    assert!(
        plugin
            .error
            .as_deref()
            .unwrap()
            .contains("regular expression")
    );
    plugin.folder = dir.path().join("missing").to_string_lossy().to_string();
    plugin.start();
    assert!(plugin.error.as_deref().unwrap().contains("is not a folder"));
    assert!(!plugin.is_running());
}

#[test]
fn settings_and_history_come_back_after_a_restart() {
    let mut plugin = GrepPlugin::new(EditShared::new());
    plugin.query = "x".to_string();
    plugin.options.regex = true;
    plugin.include = "*.rs".to_string();
    plugin.subfolders = false;
    plugin.depth = 3;
    plugin.history = vec!["x".to_string(), "y".to_string()];
    let state = plugin.save_state().unwrap();
    let mut again = GrepPlugin::new(EditShared::new());
    again.load_state(&state);
    assert_eq!(again.query, "x");
    assert!(again.options.regex);
    assert_eq!(again.include, "*.rs");
    assert!(!again.subfolders);
    assert_eq!(again.depth, 3);
    assert_eq!(again.history, ["x", "y"]);
    assert_eq!(again.exclude, DEFAULT_EXCLUDE);
}

#[test]
fn history_keeps_the_latest_first_without_repeats() {
    let mut list = Vec::new();
    for v in ["a", "b", "a"] {
        remember(&mut list, v);
    }
    assert_eq!(list, ["a", "b"]);
    for i in 0..30 {
        remember(&mut list, &i.to_string());
    }
    assert_eq!(list.len(), HISTORY);
    assert_eq!(list[0], "29");
}

/// Draw the panel the way the shell does (a resizable right side panel with
/// a vertical scroll area) and return how wide the panel ended up.
fn panel_width(ctx: &egui::Context, plugin: &mut GrepPlugin) -> f32 {
    let mut actions = Actions::default();
    let mut cx = Cx::new(&mut actions, None);
    let mut panel_id = None;
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 800.0),
            )),
            ..Default::default()
        },
        |ui| {
            // A panel's id is its salt under the parent `Ui`.
            panel_id = Some(ui.scope_id().with("grep_panel_test"));
            egui::Panel::right("grep_panel_test")
                .default_size(320.0)
                .min_size(240.0)
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink(false)
                        .show(ui, |ui| {
                            plugin.show_panel(ui, &mut cx);
                        });
                });
        },
    )
    .drop_without_applying_deltas();
    let panel_id = panel_id.expect("the frame ran");
    egui::containers::panel::PanelState::load(ctx, panel_id)
        .expect("the panel was drawn")
        .outer_rect
        .width()
}

#[test]
fn the_panel_keeps_its_width_after_a_search() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::write(
        root.join("a.txt"),
        format!("needle {}\n", "long line ".repeat(200)),
    )
    .unwrap();
    let mut plugin = plugin_on(root);
    plugin.query = "needle".to_string();
    finish(&mut plugin);
    // The search went into the history, so the history button shows.
    assert!(!plugin.history.is_empty());
    plugin.error = Some(format!("A long message {}", "word ".repeat(100)));

    let ctx = egui::Context::default();
    desk_ui::fonts::install(&ctx, desk_ui::FontChoice::Bundled);
    desk_ui::theme::apply(&ctx, 14.0, egui::ThemePreference::Dark);
    let first = (0..3)
        .map(|_| panel_width(&ctx, &mut plugin))
        .last()
        .unwrap();
    for frame in 0..60 {
        let width = panel_width(&ctx, &mut plugin);
        assert!(
            (width - first).abs() < 0.5,
            "the panel grew from {first} to {width} by frame {frame}"
        );
    }
    assert!(first < 400.0, "the panel opened {first} wide");
}
