use super::*;
use crate::shared::EditShared;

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
