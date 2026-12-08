//! A log through the real path: the plugin's provider opens it, frames run as
//! in the app, background indexing and search finish, and the results show up.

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

use std::time::{Duration, Instant};

use desk_shell::{Actions, DocumentProvider, DocumentView, Plugin};
use egui::{RawInput, Rect, pos2, vec2};
use plugin_log::LogPlugin;
use plugin_log::document::LogDocument;
use plugin_log::shared::LogPrefs;

const LOG: &str = "2026-11-02 INFO started\n\
                   2026-11-02 ERROR boom\n\
                   2026-11-02 INFO working\n\
                   2026-11-02 ERROR 日本語のエラー\n";

struct Harness {
    ctx: egui::Context,
    doc: Box<dyn DocumentView>,
}

fn provider(claim_all: bool) -> Box<dyn DocumentProvider> {
    let shared = std::rc::Rc::new(std::cell::RefCell::new(LogPrefs::from_document(
        Default::default(),
    )));
    LogPlugin::new(shared, claim_all).providers().remove(0)
}

impl Harness {
    fn open(path: &std::path::Path) -> Self {
        let provider = provider(true);
        assert!(provider.bid(path) > 0);
        let loaded = provider.load(path)().expect("load");
        // The same fonts and style the shell sets up.
        let ctx = egui::Context::default();
        desk_ui::fonts::install(&ctx, desk_ui::FontChoice::Bundled);
        desk_ui::theme::apply(&ctx, 14.0, egui::ThemePreference::Dark);
        Self {
            ctx,
            doc: provider.finish(loaded),
        }
    }

    fn frame(&mut self) {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 700.0))),
            ..RawInput::default()
        };
        let doc = &mut self.doc;
        self.ctx
            .run_ui(input, |ui| {
                let mut actions = Actions::default();
                doc.poll(ui.ctx(), &mut actions);
                egui::CentralPanel::default().show(ui, |ui| {
                    doc.show(ui, false, &mut actions);
                });
            })
            .drop_without_applying_deltas();
    }

    fn log(&mut self) -> &mut LogDocument {
        self.doc
            .as_any_mut()
            .downcast_mut::<LogDocument>()
            .expect("a log document")
    }

    /// Run frames until `done`, as background workers report in.
    fn until(&mut self, what: &str, mut done: impl FnMut(&mut LogDocument) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            self.frame();
            if done(self.log()) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn opened(dir: &tempfile::TempDir) -> Harness {
    let path = dir.path().join("app.log");
    std::fs::write(&path, LOG).unwrap();
    let mut harness = Harness::open(&path);
    harness.until("indexing", |doc| doc.state.active().is_some());
    harness
}

#[test]
fn opening_indexes_the_file_and_titles_the_tab() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = opened(&dir);
    assert_eq!(log.doc.title(), "app.log");
    assert!(!log.doc.is_dirty());
    assert!(!log.doc.can_save());
    let lines = log
        .log()
        .state
        .active()
        .unwrap()
        .domain
        .log_file
        .total_lines();
    assert_eq!(lines, 4);
}

#[test]
fn searching_finds_the_lines_and_narrowing_cuts_them_down() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = opened(&dir);

    {
        let doc = log.log();
        doc.search_panel.query_text = "ERROR".to_string();
        doc.search_panel.run_search(&mut doc.state);
    }
    log.until("the search", |doc| {
        let file = doc.state.active().unwrap();
        !file.search_running && !file.search_matches.is_empty()
    });
    let lines: Vec<u64> = log
        .log()
        .state
        .active()
        .unwrap()
        .search_matches
        .iter()
        .map(|m| m.line_number())
        .collect();
    assert_eq!(lines, [2, 4]);

    {
        let doc = log.log();
        doc.search_panel.query_text = "日本語".to_string();
        doc.search_panel.filter_within_results = true;
        doc.search_panel.run_search(&mut doc.state);
    }
    log.frame();
    let file = log.log().state.active().unwrap();
    assert_eq!(file.search_matches.len(), 1);
    assert_eq!(file.navigation.matches, [4]);
}

#[test]
fn views_and_bookmarks_work_through_commands() {
    let dir = tempfile::tempdir().unwrap();
    let mut log = opened(&dir);
    let mut actions = Actions::default();

    log.log().execute("view.table", &mut actions);
    log.frame();
    log.log().execute("view.log", &mut actions);
    log.frame();

    let doc = log.log();
    doc.state.active_mut().unwrap().ui.selected_line = Some(3);
    doc.execute("bookmark.toggle", &mut actions);
    assert!(doc.state.active().unwrap().bookmarks.contains(&3));
}

#[test]
fn a_growing_file_is_seen_after_a_reload() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.log");
    let mut log = opened(&dir);
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str("2026-11-02 INFO more\n");
    std::fs::write(&path, text).unwrap();

    log.doc.reload().unwrap();
    log.until("the reload", |doc| {
        doc.state.active().unwrap().domain.log_file.total_lines() == 5
    });
}

#[test]
fn ordinary_text_is_left_to_an_editor_unless_this_is_the_only_kind() {
    let text = std::path::Path::new("no-such-notes.txt");
    assert_eq!(provider(false).bid(text), 0);
    assert!(provider(true).bid(text) > 0);
    assert!(provider(false).bid(std::path::Path::new("app.log")) > 1);
}
