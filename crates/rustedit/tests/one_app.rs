//! The whole app on a headless context: the real shell, the real plugins, real
//! key events. What only shows when both document kinds live in one app is
//! here, chiefly that a key goes to whichever plugin the active tab belongs to.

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

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use desk_shell::instance::OpenRequest;
use desk_shell::{
    Action, CommandSpec, Cx, DocumentView, Plugin, PluginInfo, ShellApp, ShellConfig,
};
use edicore_view::{ByteOffset, LogicalLine, LogicalPos};
use egui::{Event, Key, Modifiers, RawInput, Rect, pos2, vec2};
use plugin_edit::document::TextDocument;
use plugin_log::LogPlugin;
use plugin_log::document::LogDocument;
use plugin_log::shared::LogPrefs;

const TEXT: &str = "alpha\nbeta\ngamma beta\n";
const LOG: &str = "2026-11-02 INFO started\n\
                   2026-11-02 ERROR first\n\
                   2026-11-02 INFO working\n\
                   2026-11-02 ERROR second\n";

/// Stands in for the update plugin's "close and install": asks the shell to
/// close every window.
struct QuitPlugin;

impl Plugin for QuitPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "test_quit",
            name: "Quit",
            description: "",
            default_enabled: true,
            required: true,
        }
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![CommandSpec::new("test.quit", "Quit")]
    }

    fn run_command(&mut self, _id: &str, cx: &mut Cx<'_>) {
        cx.actions.push(Action::Quit);
    }
}

struct App {
    ctx: egui::Context,
    shell: ShellApp,
    dir: tempfile::TempDir,
}

impl App {
    fn new() -> Self {
        Self::in_dir(tempfile::tempdir().unwrap(), None)
    }

    /// As launched with files on the command line.
    fn launched_with(dir: tempfile::TempDir, paths: Vec<PathBuf>) -> Self {
        Self::build(dir, None, paths)
    }

    /// An app that keeps its files in `dir`, so a second one can follow it.
    fn in_dir(dir: tempfile::TempDir, settings: Option<desk_shell::settings::Settings>) -> Self {
        Self::build(dir, settings, Vec::new())
    }

    fn build(
        dir: tempfile::TempDir,
        settings: Option<desk_shell::settings::Settings>,
        open_paths: Vec<PathBuf>,
    ) -> Self {
        let mut plugins: Vec<Box<dyn Plugin>> = plugin_edit::plugins(dir.path());
        let prefs = std::rc::Rc::new(std::cell::RefCell::new(LogPrefs::from_document(
            Default::default(),
        )));
        plugins.push(Box::new(LogPlugin::new(prefs, false)));
        plugins.push(Box::new(QuitPlugin));
        let ctx = egui::Context::default();
        let shell = ShellApp::with_context(
            &ctx,
            ShellConfig {
                app_name: "RustEditTest",
                version: "0",
                plugins,
                open_paths,
                initial_settings: settings,
                settings_path: Some(dir.path().join("shell.json")),
            },
        );
        let mut app = Self { ctx, shell, dir };
        app.frame();
        app
    }

    fn frame_with(&mut self, events: Vec<Event>, modifiers: Modifiers) {
        // Since egui 0.36 the held modifiers arrive as an event, not a field.
        let events = std::iter::once(Event::ModifiersChanged(modifiers))
            .chain(events)
            .collect();
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 800.0))),
            events,
            ..RawInput::default()
        };
        let shell = &mut self.shell;
        self.ctx
            .run_ui(input, |ui| shell.frame(ui))
            .drop_without_applying_deltas();
    }

    /// The window's close button.
    fn close_window(&mut self) {
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 800.0))),
            ..RawInput::default()
        };
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .events
            .push(egui::ViewportEvent::Close);
        let shell = &mut self.shell;
        self.ctx
            .run_ui(input, |ui| shell.frame(ui))
            .drop_without_applying_deltas();
        self.frame();
    }

    fn frame(&mut self) {
        self.frame_with(Vec::new(), Modifiers::NONE);
    }

    fn press(&mut self, key: Key, modifiers: Modifiers) {
        self.frame_with(
            vec![Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            }],
            modifiers,
        );
        // Actions queued by the key take effect on the next frame.
        self.frame();
    }

    fn type_text(&mut self, text: &str) {
        self.frame_with(vec![Event::Text(text.to_string())], Modifiers::NONE);
    }

    fn write(&self, name: &str, content: &str) -> PathBuf {
        let path = self.dir.path().join(name);
        std::fs::write(&path, content).unwrap();
        path
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&mut ShellApp) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            self.frame();
            if done(&mut self.shell) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn open(&mut self, path: &Path) {
        self.shell.request_open(path.to_path_buf());
        self.until("the tab", |shell| {
            shell.active_title().as_deref() == path.file_name().and_then(|n| n.to_str())
                && shell.pending_count() == 0
        });
    }

    fn open_text(&mut self) -> PathBuf {
        let path = self.write("notes.txt", TEXT);
        self.open(&path);
        path
    }

    fn open_log(&mut self) -> PathBuf {
        let path = self.write("app.log", LOG);
        self.open(&path);
        self.until("indexing", |shell| {
            shell
                .active_document::<LogDocument>()
                .is_some_and(|doc| doc.state.active().is_some())
        });
        path
    }

    fn log(&mut self) -> &mut LogDocument {
        self.shell.active_document::<LogDocument>().expect("a log")
    }

    fn text(&mut self) -> &mut TextDocument {
        self.shell.active_document::<TextDocument>().expect("text")
    }
}

#[test]
fn a_new_window_starts_on_a_blank_page() {
    let mut app = App::new();
    assert_eq!(app.shell.document_count(), 1);
    assert_eq!(app.text().view().document().to_string(), "");
}

#[test]
fn files_go_to_the_right_kind_of_tab() {
    let mut app = App::new();
    app.open_text();
    assert!(app.shell.active_document::<TextDocument>().is_some());
    // The first real file took the place of the untouched blank page.
    assert_eq!(app.shell.document_count(), 1);

    app.open_log();
    assert!(app.shell.active_document::<LogDocument>().is_some());
    assert_eq!(app.shell.document_count(), 2);
}

#[test]
fn commands_follow_the_active_tab() {
    let mut app = App::new();
    app.open_text();
    app.frame();
    for id in [
        "find.open",
        "goto.open",
        "edit.undo",
        "text.sort",
        "log.open_as_log",
    ] {
        assert!(app.shell.is_command_available(id), "{id} on a text tab");
    }
    for id in ["view.table", "bookmark.toggle", "edit.open_as_text"] {
        assert!(!app.shell.is_command_available(id), "{id} on a text tab");
    }

    app.open_log();
    app.frame();
    for id in ["view.table", "bookmark.toggle", "edit.open_as_text"] {
        assert!(app.shell.is_command_available(id), "{id} on a log tab");
    }
    for id in [
        "find.open",
        "goto.open",
        "edit.undo",
        "text.sort",
        "log.open_as_log",
    ] {
        assert!(!app.shell.is_command_available(id), "{id} on a log tab");
    }
    // Neither kind's own business, so always there.
    for id in ["shell.open", "shell.settings", "project.open"] {
        assert!(app.shell.is_command_available(id), "{id}");
    }
}

#[test]
fn ctrl_f_opens_the_panel_of_whichever_kind_is_active() {
    let mut app = App::new();
    app.open_text();
    app.press(Key::F, Modifiers::COMMAND);
    assert_eq!(app.shell.open_panel(), Some("find"));

    app.open_log();
    app.frame();
    assert_eq!(app.shell.open_panel(), Some("log"));
    app.press(Key::Backslash, Modifiers::COMMAND);
    assert_eq!(app.shell.open_panel(), None);
    app.press(Key::F, Modifiers::COMMAND);
    assert_eq!(app.shell.open_panel(), Some("log"));
}

#[test]
fn f3_steps_through_hits_in_a_log() {
    let mut app = App::new();
    app.open_log();
    {
        let doc = app.log();
        doc.search_panel.query_text = "ERROR".to_string();
        doc.search_panel.run_search(&mut doc.state);
    }
    app.until("the search", |shell| {
        shell.active_document::<LogDocument>().is_some_and(|doc| {
            let file = doc.state.active().unwrap();
            !file.search_running && file.navigation.matches.len() == 2
        })
    });
    let cursor = |app: &mut App| app.log().state.active().unwrap().navigation.cursor;
    assert_eq!(cursor(&mut app), Some(0));
    app.press(Key::F3, Modifiers::NONE);
    assert_eq!(cursor(&mut app), Some(1));
    app.press(Key::F3, Modifiers::SHIFT);
    assert_eq!(cursor(&mut app), Some(0));
}

#[test]
fn f3_steps_through_hits_in_text() {
    let mut app = App::new();
    app.open_text();
    app.press(Key::F, Modifiers::COMMAND);
    app.frame();
    app.type_text("beta");
    app.press(Key::F3, Modifiers::NONE);
    assert_eq!(app.text().view().selected_text().as_deref(), Some("beta"));
    assert_eq!(app.text().view().caret().pos.line.0, 1);
    app.press(Key::F3, Modifiers::NONE);
    assert_eq!(app.text().view().caret().pos.line.0, 2);
}

#[test]
fn edit_and_save_through_the_shell() {
    let mut app = App::new();
    let path = app.open_text();
    app.frame();
    app.type_text("top ");
    assert!(app.text().view().document().to_string().starts_with("top "));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), TEXT);

    app.press(Key::S, Modifiers::COMMAND);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!("top {TEXT}")
    );
}

#[test]
fn save_all_writes_every_changed_tab_and_leaves_the_rest() {
    let mut app = App::new();
    let a = app.write("a.txt", "alpha\n");
    let b = app.write("b.txt", "beta\n");
    let c = app.write("c.txt", "gamma\n");
    // Change a and c; b stays as it is.
    app.open(&a);
    app.frame();
    app.type_text("1 ");
    app.open(&b);
    app.open(&c);
    app.frame();
    app.type_text("3 ");
    assert_eq!(app.shell.document_count(), 3);
    let modified_b = std::fs::metadata(&b).unwrap().modified().unwrap();

    app.press(Key::S, Modifiers::COMMAND.plus(Modifiers::ALT));
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "1 alpha\n");
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "beta\n");
    assert_eq!(std::fs::read_to_string(&c).unwrap(), "3 gamma\n");
    assert_eq!(
        std::fs::metadata(&b).unwrap().modified().unwrap(),
        modified_b,
        "an unchanged tab is not written"
    );
    assert_eq!(app.shell.last_notice(), Some("Saved 2 files"));
}

#[test]
fn closing_an_unsaved_tab_asks_first() {
    let mut app = App::new();
    app.press(Key::N, Modifiers::COMMAND);
    let tabs = app.shell.document_count();
    app.frame();
    app.type_text("not saved");
    app.press(Key::W, Modifiers::COMMAND);
    assert!(app.shell.is_prompting());
    assert_eq!(app.shell.document_count(), tabs);
}

#[test]
fn dont_save_leaves_the_file_as_it_was_however_long_the_question_waits() {
    let mut app = App::new();
    let path = app.open_text();
    app.frame();
    app.type_text("not saved ");
    app.press(Key::W, Modifiers::COMMAND);
    assert!(app.shell.is_prompting());

    // Nothing answers for the user while the question waits.
    wait_for_background(&mut app);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), TEXT);

    app.shell
        .answer_close_prompt(desk_shell::CloseAnswer::Discard);
    app.frame();
    assert!(!app.shell.is_prompting());
    assert!(
        app.shell
            .active_document::<TextDocument>()
            .is_none_or(|doc| doc.path().is_none())
    );
    wait_for_background(&mut app);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), TEXT);
}

#[test]
fn a_named_file_is_written_only_when_saved() {
    let mut app = App::new();
    let path = app.open_text();
    app.frame();
    app.type_text("typed ");
    // However long it waits, the file is not written on its own; the tab
    // shows it is unsaved.
    wait_for_background(&mut app);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), TEXT);
    assert!(app.text().is_dirty());

    app.press(Key::S, Modifiers::COMMAND);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!("typed {TEXT}")
    );
    assert!(!app.text().is_dirty());
}

#[test]
fn dont_save_when_the_app_ends_leaves_the_file_as_it_was() {
    let mut app = App::new();
    let path = app.open_text();
    app.frame();
    app.type_text("not saved ");
    app.close_window();
    assert!(app.shell.is_prompting());
    wait_for_background(&mut app);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), TEXT);

    app.shell
        .answer_close_prompt(desk_shell::CloseAnswer::Discard);
    app.frame();
    app.frame();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), TEXT);
}

fn pointer_button(pos: egui::Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

#[test]
fn dragging_a_selection_below_the_text_keeps_scrolling_while_held_still() {
    let mut app = App::new();
    let long: String = (0..2000).map(|i| format!("line {i}\n")).collect();
    let path = app.write("long.txt", &long);
    app.open(&path);
    app.frame();

    let inside = pos2(400.0, 300.0);
    app.frame_with(vec![Event::PointerMoved(inside)], Modifiers::NONE);
    app.frame_with(vec![pointer_button(inside, true)], Modifiers::NONE);
    // Down past the bottom of the text, then the pointer stays put.
    for y in [350.0, 500.0, 700.0, 799.0] {
        app.frame_with(vec![Event::PointerMoved(pos2(400.0, y))], Modifiers::NONE);
    }
    let first = app.text().view().viewport().scroll_row;
    for _ in 0..90 {
        app.frame();
        std::thread::sleep(Duration::from_millis(10));
    }
    let later = app.text().view().viewport().scroll_row;
    assert!(later > first + 5, "scrolled from {first} to {later}");

    // The selection follows the scrolling, down to rows that were not in
    // view when the drag reached the edge.
    let (start, end) = app.text().view().selection().expect("a selection");
    assert!(end.line.0 > start.line.0 + 20, "{start:?}..{end:?}");

    // Let go: the scrolling stops.
    app.frame_with(
        vec![pointer_button(pos2(400.0, 799.0), false)],
        Modifiers::NONE,
    );
    let stopped = app.text().view().viewport().scroll_row;
    for _ in 0..20 {
        app.frame();
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(app.text().view().viewport().scroll_row, stopped);
}

#[test]
fn closing_a_log_never_asks() {
    let mut app = App::new();
    app.open_text();
    app.open_log();
    let tabs = app.shell.document_count();
    app.press(Key::W, Modifiers::COMMAND);
    assert!(!app.shell.is_prompting());
    assert_eq!(app.shell.document_count(), tabs - 1);
    assert!(app.shell.active_document::<TextDocument>().is_some());
}

#[test]
fn the_last_tab_closing_leaves_a_blank_page() {
    let mut app = App::new();
    app.open_log();
    app.press(Key::W, Modifiers::COMMAND);
    assert_eq!(app.shell.document_count(), 1);
    assert!(app.shell.active_document::<TextDocument>().is_some());
    // The search panel went with the log.
    app.frame();
    assert_eq!(app.shell.open_panel(), None);
}

#[test]
fn a_file_can_change_kind_and_back() {
    let mut app = App::new();
    app.open_text();
    app.frame();
    app.shell.run_command("log.open_as_log", &app.ctx.clone());
    app.until("the log", |shell| {
        shell.active_document::<LogDocument>().is_some() && shell.pending_count() == 0
    });
    assert_eq!(app.shell.document_count(), 1);

    app.frame();
    app.shell.run_command("edit.open_as_text", &app.ctx.clone());
    app.until("the text", |shell| {
        shell.active_document::<TextDocument>().is_some() && shell.pending_count() == 0
    });
    assert_eq!(app.text().view().document().to_string(), TEXT);
}

#[test]
fn unsaved_text_is_not_thrown_away_to_change_kind() {
    let mut app = App::new();
    let path = app.open_text();
    app.frame();
    app.type_text("edit");
    app.frame();
    app.shell.run_command("log.open_as_log", &app.ctx.clone());
    app.frame();
    app.frame();
    assert!(app.shell.active_document::<TextDocument>().is_some());
    assert!(app.text().view().document().to_string().starts_with("edit"));
    assert!(app.shell.last_notice().is_some_and(|n| n.contains("Save")));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), TEXT);
}

/// Long enough for the once-a-second document pass and recovery's pause.
fn wait_for_background(app: &mut App) {
    let until = Instant::now() + Duration::from_millis(2600);
    while Instant::now() < until {
        app.frame();
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn unsaved_text_comes_back_after_a_crash() {
    let mut app = App::new();
    app.frame();
    app.type_text("draft that was never saved");
    wait_for_background(&mut app);

    // The process dies: no shutdown, no prompts. Then it starts again.
    let App { dir, .. } = app;
    let mut again = App::in_dir(dir, None);
    // Asked first, not reopened behind the user's back.
    again.until("the question", |shell| {
        shell.is_command_available("recovery.restore")
    });
    again.frame();
    assert!(recovery_dialog_shown(&again));
    assert!(
        again
            .shell
            .active_document::<TextDocument>()
            .is_some_and(|doc| doc.view().document().to_string().is_empty())
    );
    again
        .shell
        .run_command("recovery.restore", &again.ctx.clone());
    again.until("the recovered tab", |shell| {
        shell
            .active_document::<TextDocument>()
            .is_some_and(|doc| doc.view().document().to_string() == "draft that was never saved")
    });
    // Answered: the question is gone.
    again.frame();
    assert!(!again.shell.is_command_available("recovery.restore"));

    // Saving it leaves nothing for next time.
    let saved = again.dir.path().join("draft.txt");
    again.text().save(Some(&saved)).unwrap();
    again.shell.shut_down();
    let App { dir, .. } = again;
    let mut third = App::in_dir(dir, None);
    third.until("the saved file", |shell| {
        shell.pending_count() == 0 && shell.active_title().as_deref() == Some("draft.txt")
    });
    assert_eq!(third.shell.document_count(), 1);
    assert_eq!(third.text().path(), Some(saved.as_path()));
    assert!(!third.text().is_dirty());
}

#[test]
fn closing_the_window_keeps_untitled_text_without_asking() {
    let mut app = App::new();
    app.frame();
    app.type_text("first draft");
    app.press(Key::N, Modifiers::COMMAND);
    app.frame();
    app.type_text("second draft");
    // Straight after typing: no pause for a copy to be taken first.
    app.close_window();
    assert!(!app.shell.is_prompting());

    let App { dir, .. } = app;
    let mut again = App::in_dir(dir, None);
    again.until("both untitled tabs", |shell| shell.document_count() == 2);
    // In tab order; the first takes the blank page's place and stays in front.
    // An untitled tab shows its first line, as in Notepad.
    assert_eq!(again.shell.active_title().as_deref(), Some("first draft"));
    assert_eq!(again.shell.tab_titles(0), ["first draft", "second draft"]);
    assert_eq!(again.text().view().document().to_string(), "first draft");
    assert!(again.text().is_dirty());

    // A new tab does not take a number already in use, even by a tab now
    // shown by its first line.
    again.press(Key::N, Modifiers::COMMAND);
    assert_eq!(again.shell.active_title().as_deref(), Some("Untitled 3"));
}

#[test]
fn closing_the_window_still_asks_about_a_named_file() {
    let mut app = App::new();
    app.open_text();
    app.frame();
    app.type_text("not saved ");
    app.close_window();
    assert!(app.shell.is_prompting());
}

/// Launching straight into a log used to crash on the first frame: the app's
/// own font families were installed during that frame, and only take effect
/// on the next one.
#[test]
fn launching_with_a_log_draws_the_first_frames() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("start.log");
    std::fs::write(&log, LOG).unwrap();
    let mut app = App::launched_with(dir, vec![log]);
    app.until("the log", |shell| {
        shell
            .active_document::<LogDocument>()
            .is_some_and(|doc| doc.state.active().is_some())
    });
    // The search panel, with its section headings, is up.
    app.frame();
    assert_eq!(app.shell.open_panel(), Some("log"));
}

/// Whitespace and line endings are one setting for both kinds: the menu, the
/// Settings window and every open document agree.
#[test]
fn whitespace_and_line_endings_are_one_setting_for_both_kinds() {
    let mut app = App::new();
    app.open_text();
    app.open_log();
    let log_shows = |app: &mut App| {
        let config = &app.log().state.render_config;
        (config.show_whitespace, config.show_newline_symbols)
    };
    assert_eq!(log_shows(&mut app), (false, false));

    // From a text tab.
    app.press(Key::Tab, Modifiers::COMMAND.plus(Modifiers::SHIFT));
    assert!(app.shell.active_document::<TextDocument>().is_some());
    app.shell
        .run_command("shell.show_whitespace", &app.ctx.clone());
    app.shell
        .run_command("shell.show_line_endings", &app.ctx.clone());
    app.frame();
    assert!(app.shell.settings().show_whitespace);
    assert!(app.shell.settings().show_line_endings);

    // The log tab picked it up without being touched.
    app.press(Key::Tab, Modifiers::COMMAND);
    app.frame();
    assert_eq!(log_shows(&mut app), (true, true));

    // And off again, from the log tab this time.
    app.shell
        .run_command("shell.show_whitespace", &app.ctx.clone());
    app.frame();
    app.frame();
    assert_eq!(log_shows(&mut app), (false, true));
    for id in ["shell.show_whitespace", "shell.show_line_endings"] {
        assert!(app.shell.is_command_available(id), "{id} on a log tab");
    }
}

/// What is turned on in the View menu is on disk at once: an app that
/// Windows ends at sign-out never closes normally, and the next launch still
/// has it.
#[test]
fn view_choices_are_saved_without_closing() {
    let mut app = App::new();
    app.shell
        .run_command("shell.show_whitespace", &app.ctx.clone());
    app.frame();
    let path = app.dir.path().join("shell.json");
    let saved = desk_shell::settings::Settings::load(&path);
    assert!(saved.show_whitespace);
}

fn untitled(app: &mut App, n: usize) {
    // The blank page is Untitled 1; each Ctrl+N adds the next.
    for _ in 1..n {
        app.press(Key::N, Modifiers::COMMAND);
    }
}

#[test]
fn the_toolbar_shows_its_defaults_and_what_the_user_picks() {
    let mut app = App::new();
    let buttons = |app: &App| -> Vec<String> {
        app.shell
            .toolbar_buttons()
            .into_iter()
            .map(|(id, _)| id)
            .collect()
    };
    // Display toggles, text tidying, undo and redo are there from the start.
    let shown = buttons(&app);
    for id in [
        "shell.show_whitespace",
        "edit.wrap",
        "text.remove_empty",
        "edit.undo",
        "edit.redo",
    ] {
        assert!(shown.iter().any(|b| b == id), "{id} missing: {shown:?}");
    }
    // Wrap long lines for text and for logs are one button.
    assert!(!shown.iter().any(|b| b == "log.wrap"), "{shown:?}");
    assert!(!shown.iter().any(|b| b == "shell.new"));

    // Any command in the menus can be added, or taken off, and it is kept.
    app.shell.set_on_toolbar("shell.new", true);
    app.shell.set_on_toolbar("edit.wrap", false);
    app.frame();
    let shown = buttons(&app);
    assert!(shown.iter().any(|b| b == "shell.new"));
    assert!(!shown.iter().any(|b| b == "edit.wrap"));
    let saved = std::fs::read_to_string(app.dir.path().join("shell.json")).unwrap();
    assert!(saved.contains("\"shell.new\": true"), "{saved}");

    // A button runs its command, and a toggle shows it is on.
    app.shell
        .run_command("shell.show_whitespace", &app.ctx.clone());
    app.frame();
    assert!(
        app.shell
            .toolbar_buttons()
            .iter()
            .any(|(id, _)| id == "shell.show_whitespace")
    );

    // On a log, text tools are there but cannot be pressed, and the one
    // Wrap long lines button is the log's.
    app.open_log();
    app.frame();
    let shown = buttons(&app);
    assert!(shown.iter().any(|b| b == "log.wrap"), "{shown:?}");
    assert!(!shown.iter().any(|b| b == "edit.wrap"), "{shown:?}");
    let sort = app
        .shell
        .toolbar_buttons()
        .into_iter()
        .find(|(id, _)| id == "text.sort")
        .expect("still on the toolbar");
    assert!(!sort.1, "a text tool on a log");
}

/// Undo and Redo are greyed out, in the menu and on the toolbar, while
/// there is nothing to undo or redo.
#[test]
fn undo_and_redo_grey_out_with_no_history() {
    let mut app = App::new();
    let ready = |app: &App, id: &str| -> bool {
        app.shell
            .toolbar_buttons()
            .into_iter()
            .find(|(b, _)| b == id)
            .unwrap_or_else(|| panic!("{id} on the toolbar"))
            .1
    };
    app.open_text();
    app.frame();
    assert!(!ready(&app, "edit.undo"), "undo on a file just opened");
    assert!(!ready(&app, "edit.redo"), "redo on a file just opened");

    // The frame that takes the edit already offers Undo.
    app.type_text("top ");
    assert!(ready(&app, "edit.undo"), "undo after typing");
    assert!(!ready(&app, "edit.redo"), "redo after typing");

    app.shell.run_command("edit.undo", &app.ctx.clone());
    app.frame();
    assert!(!ready(&app, "edit.undo"), "undo with everything undone");
    assert!(ready(&app, "edit.redo"), "redo after undo");

    app.shell.run_command("edit.redo", &app.ctx.clone());
    app.frame();
    assert!(ready(&app, "edit.undo"), "undo after redo");
    assert!(!ready(&app, "edit.redo"), "redo with everything redone");

    // Still applies to the tab, so it stays in the menus, just greyed.
    assert!(app.shell.is_command_available("edit.redo"));
}

#[test]
fn wrapping_long_lines_is_each_windows_own() {
    let mut app = App::new();
    untitled(&mut app, 3);
    app.shell.split_tab(0, 2);
    app.frame();
    assert_eq!(app.shell.window_count(), 2);

    app.shell.use_window(0);
    app.shell.run_command("edit.wrap", &app.ctx.clone());
    assert_eq!(app.shell.window_flags(0).get("edit.wrap"), Some(true));
    assert_eq!(app.shell.window_flags(1).get("edit.wrap"), None);
    app.frame();
    app.shell.use_window(0);
    assert!(app.text().view().snapshot().config().is_wrapped());

    // The other window still does not wrap, and turning it on and off
    // there leaves this window wrapping.
    app.shell.use_window(1);
    app.shell.run_command("edit.wrap", &app.ctx.clone());
    assert_eq!(app.shell.window_flags(1).get("edit.wrap"), Some(true));
    app.shell.run_command("edit.wrap", &app.ctx.clone());
    assert_eq!(app.shell.window_flags(1).get("edit.wrap"), Some(false));
    assert_eq!(app.shell.window_flags(0).get("edit.wrap"), Some(true));

    // A window split off starts the way its window was.
    app.shell.split_tab(0, 1);
    app.frame();
    assert_eq!(app.shell.window_count(), 3);
    assert_eq!(app.shell.window_flags(2).get("edit.wrap"), Some(true));
}

/// Whether tab `i` of the window in use shows whole within the window.
fn tab_in_view(app: &App, i: usize) -> bool {
    let rect = app.shell.tab_rects()[i];
    rect.left() >= 0.0 && rect.right() <= 1200.0
}

/// Frames enough for egui's scrolling animation (at most 0.3 s) to end.
fn settle(app: &mut App) {
    for _ in 0..40 {
        app.frame();
    }
}

/// A click of `button` at `pos`: pressed in one frame, released in the next.
fn click_with(app: &mut App, pos: egui::Pos2, button: egui::PointerButton) {
    let event = |pressed| Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: Modifiers::NONE,
    };
    app.frame_with(vec![Event::PointerMoved(pos), event(true)], Modifiers::NONE);
    app.frame_with(vec![event(false)], Modifiers::NONE);
    app.frame();
}

#[test]
fn a_middle_click_on_a_tab_closes_it() {
    let mut app = App::new();
    untitled(&mut app, 3);
    settle(&mut app);
    assert_eq!(
        app.shell.tab_titles(0),
        ["Untitled 1", "Untitled 2", "Untitled 3"]
    );
    // On the name, not the close button beside it.
    let tab = app.shell.tab_rects()[1];
    let on_name = egui::pos2(tab.left() + 12.0, tab.center().y);
    click_with(&mut app, on_name, egui::PointerButton::Middle);
    assert_eq!(app.shell.tab_titles(0), ["Untitled 1", "Untitled 3"]);
    // The tab in front stays in front.
    assert_eq!(app.shell.active_title().as_deref(), Some("Untitled 3"));

    // A secondary click does not close one.
    let tab = app.shell.tab_rects()[0];
    let on_name = egui::pos2(tab.left() + 12.0, tab.center().y);
    click_with(&mut app, on_name, egui::PointerButton::Secondary);
    assert_eq!(app.shell.tab_titles(0), ["Untitled 1", "Untitled 3"]);
}

/// A turn of the wheel by `y` (wheel up is positive) with `modifiers` held.
fn wheel(app: &mut App, unit: egui::MouseWheelUnit, y: f32, modifiers: Modifiers) {
    let event = Event::MouseWheel {
        unit,
        delta: vec2(0.0, y),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers,
    };
    app.frame_with(
        vec![Event::PointerMoved(pos2(400.0, 300.0)), event],
        modifiers,
    );
}

#[test]
fn ctrl_and_the_wheel_step_through_the_tabs() {
    let mut app = App::new();
    untitled(&mut app, 3);
    let line = egui::MouseWheelUnit::Line;
    let active = |app: &App| app.shell.active_title();
    assert_eq!(active(&app).as_deref(), Some("Untitled 3"));

    // Wheel up: back one tab a notch, and no further than the first.
    wheel(&mut app, line, 1.0, Modifiers::COMMAND);
    assert_eq!(active(&app).as_deref(), Some("Untitled 2"));
    wheel(&mut app, line, 2.0, Modifiers::COMMAND);
    assert_eq!(active(&app).as_deref(), Some("Untitled 1"));
    wheel(&mut app, line, 1.0, Modifiers::COMMAND);
    assert_eq!(active(&app).as_deref(), Some("Untitled 1"));

    // Wheel down: on to the next.
    wheel(&mut app, line, -1.0, Modifiers::COMMAND);
    assert_eq!(active(&app).as_deref(), Some("Untitled 2"));

    // A touchpad's small movements add up to a notch.
    let point = egui::MouseWheelUnit::Point;
    wheel(&mut app, point, -25.0, Modifiers::COMMAND);
    assert_eq!(active(&app).as_deref(), Some("Untitled 2"));
    wheel(&mut app, point, -25.0, Modifiers::COMMAND);
    assert_eq!(active(&app).as_deref(), Some("Untitled 3"));

    // Without Ctrl the wheel leaves the tabs alone.
    wheel(&mut app, line, 1.0, Modifiers::NONE);
    assert_eq!(active(&app).as_deref(), Some("Untitled 3"));
}

#[test]
fn ctrl_and_the_wheel_do_not_scroll_the_text() {
    let mut app = App::new();
    let long: String = (0..2000).map(|i| format!("line {i}\n")).collect();
    let path = app.write("long.txt", &long);
    app.open(&path);
    app.frame();
    let line = egui::MouseWheelUnit::Line;

    wheel(&mut app, line, -3.0, Modifiers::COMMAND);
    app.frame();
    assert_eq!(app.text().view().viewport().scroll_row, 0);

    // The same turn without Ctrl scrolls.
    wheel(&mut app, line, -3.0, Modifiers::NONE);
    app.frame();
    assert!(app.text().view().viewport().scroll_row > 0);
}

#[test]
fn the_tab_in_front_scrolls_into_view_when_there_are_too_many_to_show() {
    let mut app = App::new();
    untitled(&mut app, 40);
    settle(&mut app);
    let last = app.shell.tab_rects().len() - 1;
    assert_eq!(last, 39);
    // Far more tabs than the row can show.
    assert!(app.shell.tab_rects()[last].right() - app.shell.tab_rects()[0].left() > 2400.0);
    // The new one, at the far end, shows.
    assert!(tab_in_view(&app, last), "{:?}", app.shell.tab_rects()[last]);
    assert!(!tab_in_view(&app, 0));
    assert_eq!(app.shell.active_title().as_deref(), Some("Untitled 40"));

    // Ctrl+Tab round to the first: back at the start of the row.
    app.press(Key::Tab, Modifiers::COMMAND);
    settle(&mut app);
    assert_eq!(app.shell.active_title().as_deref(), Some("Untitled 1"));
    assert!(tab_in_view(&app, 0), "{:?}", app.shell.tab_rects()[0]);
    assert!(!tab_in_view(&app, last));

    // Ctrl+Shift+Tab back to the last one.
    app.press(Key::Tab, Modifiers::COMMAND | Modifiers::SHIFT);
    settle(&mut app);
    assert_eq!(app.shell.active_title().as_deref(), Some("Untitled 40"));
    assert!(tab_in_view(&app, last));
}

#[test]
fn a_tab_dragged_along_the_row_moves_there() {
    let mut app = App::new();
    untitled(&mut app, 3);
    app.press(Key::Tab, Modifiers::COMMAND); // Untitled 1 in front
    assert_eq!(app.shell.active_title().as_deref(), Some("Untitled 1"));

    // Let go after the last tab.
    app.shell.move_tab(0, 0, 3);
    assert_eq!(
        app.shell.tab_titles(0),
        ["Untitled 2", "Untitled 3", "Untitled 1"]
    );
    // The tab in front stays in front, wherever it went.
    assert_eq!(app.shell.active_title().as_deref(), Some("Untitled 1"));

    // And back to the start.
    app.shell.move_tab(0, 2, 0);
    assert_eq!(
        app.shell.tab_titles(0),
        ["Untitled 1", "Untitled 2", "Untitled 3"]
    );
    assert_eq!(app.shell.active_title().as_deref(), Some("Untitled 1"));
    // Ctrl+Tab follows the new order.
    app.press(Key::Tab, Modifiers::COMMAND);
    assert_eq!(app.shell.active_title().as_deref(), Some("Untitled 2"));
}

#[test]
fn a_tab_dragged_out_gets_its_own_window_and_can_go_back() {
    let mut app = App::new();
    let notes = app.open_text();
    untitled(&mut app, 2);
    assert_eq!(app.shell.tab_titles(0), ["notes.txt", "Untitled 2"]);

    app.shell.split_tab(0, 0);
    app.frame();
    assert_eq!(app.shell.window_count(), 2);
    assert_eq!(app.shell.tab_titles(0), ["Untitled 2"]);
    assert_eq!(app.shell.tab_titles(1), ["notes.txt"]);
    // The new window is in front, showing the tab that moved.
    assert_eq!(app.shell.front_window(), 1);
    assert_eq!(app.shell.active_title().as_deref(), Some("notes.txt"));

    // A new tab goes to the window in front, numbered across both. (Keys
    // reach only the first window here, so the command is run directly.)
    app.shell.run_command("shell.new", &app.ctx.clone());
    assert_eq!(app.shell.tab_titles(1), ["notes.txt", "Untitled 3"]);

    // Opening a file already open elsewhere shows it there, not twice.
    app.shell.use_window(0);
    app.shell.request_open(notes.clone());
    app.frame();
    assert_eq!(app.shell.tab_titles(0), ["Untitled 2"]);
    assert_eq!(app.shell.tab_titles(1), ["notes.txt", "Untitled 3"]);

    // Back into the first window. Its blank page gives way, as it does to
    // a file opened there.
    app.shell.move_tab_to_window(1, 0, 0, 0);
    app.frame();
    assert_eq!(app.shell.tab_titles(0), ["notes.txt"]);
    assert_eq!(app.shell.tab_titles(1), ["Untitled 3"]);

    // The second window's last tab leaving takes the window with it.
    app.shell.move_tab_to_window(1, 0, 0, 1);
    app.frame();
    assert_eq!(app.shell.window_count(), 1);
    assert_eq!(app.shell.tab_titles(0), ["notes.txt", "Untitled 3"]);
    assert_eq!(app.shell.active_title().as_deref(), Some("Untitled 3"));
}

#[test]
fn the_first_window_closing_hands_its_place_to_another() {
    let mut app = App::new();
    app.open_text();
    untitled(&mut app, 2);
    app.shell.split_tab(0, 1);
    app.frame();
    assert_eq!(app.shell.window_count(), 2);

    // Nothing unsaved in the first window: it goes, the app stays.
    app.shell.close_window_at(0);
    app.frame();
    assert_eq!(app.shell.window_count(), 1);
    assert_eq!(app.shell.tab_titles(0), ["Untitled 2"]);
    assert!(!app.shell.is_prompting());
}

#[test]
fn a_second_launch_opens_its_files_in_front_and_a_bare_one_gets_a_new_window() {
    let mut app = App::new();
    let (tx, rx) = std::sync::mpsc::channel();
    app.shell.accept_requests(rx);
    app.open_text();
    untitled(&mut app, 2);
    app.shell.split_tab(0, 0);
    app.frame();
    app.shell.use_window(1);

    let other = app.write("other.txt", TEXT);
    tx.send(OpenRequest { paths: vec![other] }).unwrap();
    app.until("the file in the second window", |shell| {
        shell.pending_count() == 0 && shell.tab_titles(1).len() == 2
    });
    assert_eq!(app.shell.window_count(), 2);
    assert_eq!(app.shell.tab_titles(1), ["notes.txt", "other.txt"]);
    assert_eq!(app.shell.tab_titles(0), ["Untitled 2"]);
    assert_eq!(app.shell.active_title().as_deref(), Some("other.txt"));

    // Launched again with nothing: a window of its own with a blank tab, and
    // the other windows keep their tabs.
    tx.send(OpenRequest::default()).unwrap();
    app.frame();
    assert_eq!(app.shell.window_count(), 3);
    assert_eq!(app.shell.tab_titles(2), ["Untitled 3"]);
    assert_eq!(app.shell.tab_titles(1), ["notes.txt", "other.txt"]);
    assert_eq!(app.shell.tab_titles(0), ["Untitled 2"]);
    assert_eq!(app.shell.active_title().as_deref(), Some("Untitled 3"));
}

#[test]
fn closing_one_of_two_windows_asks_about_its_untitled_text() {
    let mut app = App::new();
    untitled(&mut app, 2);
    app.frame();
    app.type_text("draft");
    app.shell.split_tab(0, 1);
    app.frame();

    // Not the app ending: closing this window closes its tabs, and an
    // unsaved tab closing is asked about.
    app.shell.close_window_at(1);
    app.frame();
    assert!(app.shell.is_prompting());
    assert_eq!(app.shell.window_count(), 2);
}

#[test]
fn closing_one_window_leaves_the_others_recovery_copies() {
    let mut app = App::new();
    app.open_text();
    app.frame();
    app.type_text("not saved ");
    untitled(&mut app, 2);
    app.shell.split_tab(0, 1);
    app.frame();
    wait_for_background(&mut app);

    // A window with nothing unsaved closes without a prompt...
    app.shell.close_window_at(1);
    app.frame();
    assert!(!app.shell.is_prompting());
    assert_eq!(app.shell.window_count(), 1);
    wait_for_background(&mut app);

    // ...and the copy of the first window's unsaved file is still there when
    // the process dies afterwards.
    let App { dir, .. } = app;
    let mut again = App::in_dir(dir, None);
    again.until("the question", |shell| {
        shell.is_command_available("recovery.restore")
    });
    again
        .shell
        .run_command("recovery.restore", &again.ctx.clone());
    again.until("the recovered file", |shell| {
        shell
            .active_document::<TextDocument>()
            .is_some_and(|doc| doc.view().document().to_string().starts_with("not saved "))
    });
}

#[test]
fn closing_every_window_keeps_the_untitled_text_of_all_of_them() {
    let mut app = App::new();
    app.frame();
    app.type_text("first window");
    app.press(Key::N, Modifiers::COMMAND);
    app.frame();
    app.type_text("second window");
    app.shell.split_tab(0, 1);
    app.frame();
    assert_eq!(app.shell.window_count(), 2);

    // What installing an update does: every window closes.
    app.shell.run_command("test.quit", &app.ctx.clone());
    app.frame();
    app.frame();
    assert!(!app.shell.is_prompting());

    let App { dir, .. } = app;
    let mut again = App::in_dir(dir, None);
    again.until("both untitled tabs", |shell| shell.document_count() == 2);
    let mut texts: Vec<String> = Vec::new();
    for _ in 0..2 {
        texts.push(again.text().view().document().to_string());
        again.press(Key::Tab, Modifiers::COMMAND);
    }
    texts.sort();
    assert_eq!(texts, ["first window", "second window"]);
}

#[test]
fn closing_every_window_still_asks_about_a_named_file_in_any_of_them() {
    let mut app = App::new();
    untitled(&mut app, 2);
    app.shell.split_tab(0, 1);
    app.frame();
    app.shell.use_window(1);
    app.open_text();
    // Keys reach only the first window here: edit the file directly.
    app.text().replace_selection("not saved ");
    assert!(app.text().is_dirty());

    app.shell.use_window(0);
    app.shell.run_command("test.quit", &app.ctx.clone());
    app.frame();
    app.frame();
    assert!(app.shell.is_prompting());
    // The window with the file comes forward to ask.
    assert_eq!(app.shell.front_window(), 1);
}

#[test]
fn tools_remove_empty_lines_in_one_undo() {
    let mut app = App::new();
    app.text().replace_all_text("a\r\n\r\n  \r\nb\n\nc");
    app.frame();
    assert!(app.shell.is_command_available("text.remove_empty"));
    app.shell.run_command("text.remove_empty", &app.ctx.clone());
    app.frame();
    assert_eq!(app.text().view().document().to_string(), "a\r\nb\nc");
    // One Ctrl+Z brings every removed line back.
    app.press(Key::Z, Modifiers::COMMAND);
    assert_eq!(
        app.text().view().document().to_string(),
        "a\r\n\r\n  \r\nb\n\nc"
    );
}

#[test]
fn log_viewing_can_be_switched_off_and_then_logs_open_as_text() {
    let mut settings = desk_shell::settings::Settings::default();
    settings.plugin_enabled.insert("log".into(), false);
    let mut app = App::in_dir(tempfile::tempdir().unwrap(), Some(settings));
    let path = app.write("app.log", LOG);
    app.open(&path);
    assert!(app.shell.active_document::<LogDocument>().is_none());
    assert_eq!(app.text().view().document().to_string(), LOG);
    // Its commands go with it.
    assert!(!app.shell.is_command_available("log.open_as_log"));
    assert!(!app.shell.is_command_available("view.table"));
}

/// Change a file the way another program would, with a clearly later time.
fn change_on_disk(path: &Path, content: &str) {
    std::fs::write(path, content).unwrap();
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + Duration::from_secs(2))
        .unwrap();
}

fn disk_dialog_shown(app: &App) -> bool {
    app.ctx
        .memory(|m| m.area_rect(egui::Id::unique("disk_changes.dialog")))
        .is_some()
}

fn recovery_dialog_shown(app: &App) -> bool {
    app.ctx
        .memory(|m| m.area_rect(egui::Id::unique("recovery.dialog")))
        .is_some()
}

#[test]
fn a_file_changed_on_disk_without_unsaved_changes_is_reloaded() {
    let mut app = App::new();
    let path = app.open_text();
    change_on_disk(&path, "from another program\n");
    app.until("the reload", |shell| {
        shell
            .active_document::<TextDocument>()
            .is_some_and(|doc| doc.view().document().to_string() == "from another program\n")
    });
    assert!(!app.text().is_dirty());
    assert!(!disk_dialog_shown(&app));
    assert!(
        app.shell
            .last_notice()
            .is_some_and(|n| n.contains("reloaded"))
    );
}

#[test]
fn unsaved_changes_and_a_change_on_disk_ask_which_to_keep() {
    let mut app = App::new();
    let path = app.open_text();
    app.frame();
    app.type_text("mine ");
    change_on_disk(&path, "theirs\n");
    app.until("the question", |shell| {
        shell.is_command_available("disk_changes.keep")
    });
    app.frame();
    assert!(disk_dialog_shown(&app));
    assert!(app.shell.is_command_available("disk_changes.reload"));

    // While nobody has answered, the file stays as the other program left it.
    wait_for_background(&mut app);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "theirs\n");
}

#[test]
fn keeping_my_changes_saves_them_over_the_file_and_asks_no_more() {
    let mut app = App::new();
    let path = app.open_text();
    app.frame();
    app.type_text("mine ");
    change_on_disk(&path, "theirs\n");
    app.until("the question", |shell| {
        shell.is_command_available("disk_changes.keep")
    });

    app.shell.run_command("disk_changes.keep", &app.ctx.clone());
    app.frame();
    assert!(!app.shell.is_command_available("disk_changes.keep"));
    // Kept, not written: that waits for a save.
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "theirs\n");
    app.press(Key::S, Modifiers::COMMAND);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!("mine {TEXT}")
    );
    assert!(!app.text().is_dirty());
    assert!(!app.shell.is_command_available("disk_changes.keep"));
}

#[test]
fn discarding_my_changes_shows_the_file_and_undo_brings_them_back() {
    let mut app = App::new();
    let path = app.open_text();
    app.frame();
    app.type_text("mine ");
    change_on_disk(&path, "theirs\n");
    app.until("the question", |shell| {
        shell.is_command_available("disk_changes.reload")
    });

    app.shell
        .run_command("disk_changes.reload", &app.ctx.clone());
    app.frame();
    assert_eq!(app.text().view().document().to_string(), "theirs\n");
    assert!(!app.text().is_dirty());
    assert!(!app.shell.is_command_available("disk_changes.keep"));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "theirs\n");

    app.press(Key::Z, Modifiers::COMMAND);
    assert_eq!(
        app.text().view().document().to_string(),
        format!("mine {TEXT}")
    );
    assert!(app.text().is_dirty());
}

/// A workspace keeps untitled text as files in its folder, named after the
/// tab, and brings the tabs back at the next start: once, not a second time
/// from Recovery.
#[test]
fn a_workspace_keeps_untitled_text_in_its_folder() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("work");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("work.rews");
    std::fs::write(&file, r#"{"version":1,"tabs":[]}"#).unwrap();
    let mut settings = desk_shell::settings::Settings::default();
    settings.plugin_state.insert(
        "workspace".to_string(),
        serde_json::json!({ "active": file }),
    );

    let mut app = App::in_dir(dir, Some(settings));
    for id in ["workspace.new", "workspace.open", "workspace.close"] {
        assert!(app.shell.is_command_available(id), "{id}");
    }
    app.type_text("plan for today");
    app.close_window();
    assert!(!app.shell.is_prompting());
    assert_eq!(
        std::fs::read_to_string(folder.join("plan for today.txt")).unwrap(),
        "plan for today"
    );

    let App { dir, .. } = app;
    let mut again = App::in_dir(dir, None);
    again.until("the kept tab", |shell| {
        shell.active_title().as_deref() == Some("plan for today")
    });
    again.frame();
    assert_eq!(again.shell.document_count(), 1);
    assert!(!again.shell.is_command_available("recovery.restore"));
}

/// Saving an untitled tab of a workspace writes it onto the file the
/// workspace already keeps it in, with no save dialog to ask whether to
/// overwrite that same file.
#[test]
fn saving_a_workspace_tab_writes_its_own_file_without_asking() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("work");
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("work.rews");
    std::fs::write(&file, r#"{"version":1,"tabs":[]}"#).unwrap();
    let mut settings = desk_shell::settings::Settings::default();
    settings.plugin_state.insert(
        "workspace".to_string(),
        serde_json::json!({ "active": file }),
    );

    let mut app = App::in_dir(dir, Some(settings));
    app.type_text("plan for today");
    app.shell.run_command("shell.save", &app.ctx.clone());
    app.frame();
    let kept = folder.join("plan for today.txt");
    assert_eq!(app.text().path(), Some(kept.as_path()));
    assert!(!app.text().is_dirty());
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), "plan for today");
    // Saved onto its own file: the workspace keeps that file.
    app.frame();
    assert!(kept.exists());
}

/// A tab is as wide as its name: a short name gives a narrow tab, a long one,
/// Japanese or not, stops at the cap and is cut short rather than widening it.
#[test]
fn tab_width_follows_its_name_up_to_a_cap() {
    let mut app = App::new();
    app.type_text("会議のメモと来週の予定とその他いろいろ長い題名");
    let short = app.write("a.txt", "x");
    app.open(&short);
    let long = app.write(
        "a very long file name that would not fit in any tab at all.txt",
        "x",
    );
    app.open(&long);
    let middle = app.write("notes.txt", "x");
    app.open(&middle);
    app.frame();
    let widths: Vec<f32> = app.shell.tab_rects().iter().map(|r| r.width()).collect();
    assert_eq!(widths.len(), 4);
    // The rects include the close button, so compare against each other and
    // allow for it on the cap.
    let (japanese, short, long, middle) = (widths[0], widths[1], widths[2], widths[3]);
    assert!(short < middle, "{widths:?}");
    assert!(middle < long, "{widths:?}");
    assert!(short < desk_shell::app::TAB_MAX_WIDTH / 2.0, "{widths:?}");
    assert!(
        (japanese - long).abs() < 0.5,
        "both long names stop at the cap: {widths:?}"
    );
    assert!(long >= desk_shell::app::TAB_MAX_WIDTH, "{widths:?}");
    assert!(long < desk_shell::app::TAB_MAX_WIDTH + 40.0, "{widths:?}");
    // The names themselves are untouched: only the drawing is cut.
    assert_eq!(
        app.shell.tab_titles(0)[0],
        "会議のメモと来週の予定とその他いろいろ長い題名"
    );
}

// The tests on text editing, IME composition, preview tabs and the workspace sidebar.
#[path = "one_app/editing_and_workspace.rs"]
mod editing_and_workspace;
