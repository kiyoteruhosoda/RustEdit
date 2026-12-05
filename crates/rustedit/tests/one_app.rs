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
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 800.0))),
            modifiers,
            events,
            ..RawInput::default()
        };
        let shell = &mut self.shell;
        let _ = self.ctx.run(input, |ctx| shell.frame(ctx));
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
        let _ = self.ctx.run(input, |ctx| shell.frame(ctx));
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
        .memory(|m| m.area_rect(egui::Id::new("disk_changes.dialog")))
        .is_some()
}

fn recovery_dialog_shown(app: &App) -> bool {
    app.ctx
        .memory(|m| m.area_rect(egui::Id::new("recovery.dialog")))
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
    Event::Ime(egui::ImeEvent::Preedit(text.to_string()))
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
    let _ = app.ctx.run(input, |ctx| shell.frame(ctx));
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
