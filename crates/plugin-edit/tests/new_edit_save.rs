//! The whole round trip: create a document, edit it with real input events,
//! save it, and read back what is on disk.
//!
//! Documents come from the edit plugin's own provider, and keys go through the
//! same `show` the app calls each frame, so this covers the path a user's
//! keystrokes take. Only the file dialog is left out: it just supplies the path
//! that `save` receives here.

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

use desk_shell::{Actions, DocumentProvider, DocumentView, Plugin};
use egui::{Event, Key, Modifiers, RawInput, Rect, pos2, vec2};
use plugin_edit::document::TextDocument;
use plugin_edit::encoding::{self, TextEncoding};
use plugin_edit::features::edit::EditPlugin;
use plugin_edit::shared::EditShared;

/// A document on screen, in a headless egui.
struct Harness {
    ctx: egui::Context,
    doc: Box<dyn DocumentView>,
    provider: Box<dyn DocumentProvider>,
    /// What the last frame asked of the platform (IME position and so on).
    output: egui::PlatformOutput,
}

fn provider() -> Box<dyn DocumentProvider> {
    let mut plugin = EditPlugin::new(EditShared::new());
    plugin.providers().remove(0)
}

impl Harness {
    fn new_document() -> Self {
        let provider = provider();
        let doc = provider.new_empty("Untitled 1").expect("text can be new");
        Self::around(doc, provider)
    }

    fn open(path: &Path) -> Self {
        let provider = provider();
        assert!(provider.bid(path) > 0);
        let loaded = provider.load(path)().expect("the file loads");
        let doc = provider.finish(loaded);
        Self::around(doc, provider)
    }

    fn around(doc: Box<dyn DocumentView>, provider: Box<dyn DocumentProvider>) -> Self {
        let mut harness = Self {
            ctx: egui::Context::default(),
            doc,
            provider,
            output: egui::PlatformOutput::default(),
        };
        // The first frame takes the keyboard focus, as the app does for a tab.
        harness.frame(Vec::new(), true);
        harness
    }

    fn frame(&mut self, events: Vec<Event>, take_focus: bool) {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))),
            events,
            ..RawInput::default()
        };
        let doc = &mut self.doc;
        let output = self.ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let mut actions = Actions::default();
                doc.show(ui, take_focus, &mut actions);
            });
        });
        self.output = output.platform_output.clone();
        // No renderer here: let go of the texture changes on purpose.
        output.drop_without_applying_deltas();
    }

    fn send(&mut self, events: Vec<Event>) {
        self.frame(events, false);
    }

    fn type_text(&mut self, text: &str) {
        self.send(vec![Event::Text(text.to_string())]);
    }

    fn press(&mut self, key: Key, modifiers: Modifiers) {
        self.send(vec![Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }]);
    }

    fn text(&mut self) -> String {
        let doc = self.doc.as_any_mut().downcast_mut::<TextDocument>();
        doc.expect("a text document").view().document().to_string()
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rustedit-e2e-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn new_edit_save_and_reopen() {
    let dir = TempDir::new("basic");
    let path = dir.file("note.txt");

    // New: empty, unnamed, nothing to save.
    let mut editor = Harness::new_document();
    assert_eq!(editor.doc.title(), "Untitled 1");
    assert_eq!(editor.doc.path(), None);
    assert!(!editor.doc.is_dirty());
    assert_eq!(editor.text(), "");

    // Edit: typing, a new line, Japanese, a correction.
    editor.type_text("hello");
    assert!(editor.doc.is_dirty());
    // Untitled, it is named by its first line, as in Notepad.
    assert_eq!(editor.doc.title(), "hello");
    assert_eq!(editor.doc.given_title(), "Untitled 1");
    assert_eq!(
        editor.doc.suggested_file_name().as_deref(),
        Some("hello.txt")
    );
    editor.press(Key::Enter, Modifiers::NONE);
    editor.type_text("日本語のテキスト");
    editor.press(Key::Backspace, Modifiers::NONE);
    editor.type_text("ト!");
    let expected = format!("hello{}日本語のテキスト!", newline());
    assert_eq!(editor.text(), expected);

    // Save: a name arrives, the mark clears, the bytes are on disk.
    editor.doc.save(Some(&path)).unwrap();
    assert!(!editor.doc.is_dirty());
    assert_eq!(editor.doc.title(), "note.txt");
    assert_eq!(
        editor.doc.suggested_file_name().as_deref(),
        Some("note.txt")
    );
    assert_eq!(editor.doc.path(), Some(path.as_path()));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);

    // Reopen: the same text, and not marked as changed.
    let mut reopened = Harness::open(&path);
    assert_eq!(reopened.text(), expected);
    assert_eq!(reopened.doc.title(), "note.txt");
    assert!(!reopened.doc.is_dirty());
}

/// What Enter inserts in a document with no line endings yet.
fn newline() -> &'static str {
    edicore_text::Document::new().line_endings().insert_text()
}

#[test]
fn editing_after_a_save_marks_it_again_and_saves_to_the_same_file() {
    let dir = TempDir::new("again");
    let path = dir.file("note.txt");
    let mut editor = Harness::new_document();
    editor.type_text("one");
    editor.doc.save(Some(&path)).unwrap();

    editor.type_text(" two");
    assert!(editor.doc.is_dirty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one");

    // Plain Save: no path given, it goes back where it came from.
    editor.doc.save(None).unwrap();
    assert!(!editor.doc.is_dirty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one two");
}

#[test]
fn a_new_document_cannot_save_without_a_name() {
    let mut editor = Harness::new_document();
    editor.type_text("text");
    assert!(editor.doc.save(None).is_err());
    assert!(editor.doc.is_dirty());
}

#[test]
fn undo_and_redo_are_what_gets_saved() {
    let dir = TempDir::new("undo");
    let path = dir.file("note.txt");
    let mut editor = Harness::new_document();
    editor.type_text("keep");
    editor.doc.save(Some(&path)).unwrap();
    editor.press(Key::Enter, Modifiers::NONE);
    editor.type_text("drop");

    editor.press(Key::Z, Modifiers::COMMAND);
    editor.press(Key::Z, Modifiers::COMMAND);
    assert_eq!(editor.text(), "keep");
    editor.doc.save(None).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep");

    editor.press(Key::Y, Modifiers::COMMAND);
    assert_ne!(editor.text(), "keep");
}

#[test]
fn paste_selection_and_ime_commit_all_reach_the_file() {
    let dir = TempDir::new("input");
    let path = dir.file("note.txt");
    let mut editor = Harness::new_document();

    editor.type_text("replace me");
    editor.press(Key::A, Modifiers::CTRL);
    editor.send(vec![Event::Paste("pasted".to_string())]);
    assert_eq!(editor.text(), "pasted");

    // Composing text stays out of the document until it is committed.
    editor.send(vec![Event::Ime(egui::ImeEvent::Preedit {
        text: "にほ".to_string(),
        active_range_chars: None,
    })]);
    assert_eq!(editor.text(), "pasted");
    editor.send(vec![Event::Ime(egui::ImeEvent::Commit("日本".to_string()))]);
    assert_eq!(editor.text(), "pasted日本");

    editor.doc.save(Some(&path)).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "pasted日本");
}

#[test]
fn an_existing_file_keeps_its_encoding_and_line_endings() {
    let dir = TempDir::new("keep");
    let path = dir.file("old.txt");
    let original = encoding::encode("一行目\r\n二行目\r\n", TextEncoding::ShiftJis).unwrap();
    std::fs::write(&path, original).unwrap();

    let mut editor = Harness::open(&path);
    assert!(!editor.doc.is_dirty());
    editor.press(Key::End, Modifiers::COMMAND);
    editor.type_text("三行目");
    editor.press(Key::Enter, Modifiers::NONE);
    editor.doc.save(None).unwrap();

    let decoded = encoding::decode(&std::fs::read(&path).unwrap());
    assert_eq!(decoded.encoding, TextEncoding::ShiftJis);
    assert_eq!(decoded.text, "一行目\r\n二行目\r\n三行目\r\n");
}

#[test]
fn from_text_starts_unsaved_and_saving_clears_that() {
    let dir = TempDir::new("fromtext");
    let path = dir.file("out.txt");
    let provider = provider();
    let doc = provider.new_with_text("Output", "tool output").unwrap();
    let mut editor = Harness::around(doc, provider);
    assert!(editor.doc.is_dirty());
    editor.doc.save(Some(&path)).unwrap();
    assert!(!editor.doc.is_dirty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "tool output");
    let _ = editor.provider.bid(&path);
}

#[test]
fn the_ime_follows_the_caret() {
    let mut editor = Harness::new_document();
    let start = editor
        .output
        .ime
        .expect("a focused editor asks for the IME");
    editor.type_text("abc");
    editor.press(Key::Enter, Modifiers::NONE);
    editor.type_text("de");
    let after = editor.output.ime.expect("still asking");
    // One line down and two characters in: the IME sits where the next
    // character will appear, not at a corner of the editor.
    assert!(after.rect.min.y > start.rect.min.y);
    assert!(after.rect.min.x > start.rect.min.x);
    assert!(after.rect.height() < 40.0, "{:?}", after.rect);
    assert!(after.rect.width() < 40.0, "{:?}", after.rect);
}

#[test]
fn undo_back_to_the_saved_text_clears_the_unsaved_mark() {
    let dir = TempDir::new("undo-mark");
    let path = dir.file("note.txt");
    let mut editor = Harness::new_document();
    editor.type_text("saved");
    editor.doc.save(Some(&path)).unwrap();
    assert!(!editor.doc.is_dirty());

    editor.type_text(" more");
    assert!(editor.doc.is_dirty());
    editor.press(Key::Z, Modifiers::COMMAND);
    assert_eq!(editor.text(), "saved");
    assert!(!editor.doc.is_dirty(), "back to what is on disk");

    editor.press(Key::Y, Modifiers::COMMAND);
    assert!(editor.doc.is_dirty());
    editor.press(Key::Z, Modifiers::COMMAND);
    editor.press(Key::Z, Modifiers::COMMAND);
    assert_eq!(editor.text(), "");
    assert!(
        editor.doc.is_dirty(),
        "before the save is not what is on disk"
    );
}

#[test]
fn untitled_tab_is_named_by_its_first_line() {
    let mut editor = Harness::new_document();

    // Leading blank lines and spaces are skipped; inner whitespace is one space.
    editor.press(Key::Enter, Modifiers::NONE);
    editor.type_text("   Shopping\tlist  for  Monday   ");
    editor.press(Key::Enter, Modifiers::NONE);
    editor.type_text("milk");
    assert_eq!(editor.doc.title(), "Shopping list for Monday");
    assert_eq!(
        editor.doc.suggested_file_name().as_deref(),
        Some("Shopping list for Monday.txt")
    );

    // Erased again, it goes back to its given name.
    editor.press(Key::A, Modifiers::CTRL);
    editor.press(Key::Delete, Modifiers::NONE);
    assert_eq!(editor.text(), "");
    assert_eq!(editor.doc.title(), "Untitled 1");
    assert_eq!(editor.doc.suggested_file_name(), None);

    // A long line is cut short; characters Windows refuses leave the file name.
    editor.type_text(
        "会議メモ: 2026/11/18 <議題> 予算?・人員*配置について、長い長い長い長い長い説明",
    );
    let title = editor.doc.title();
    assert_eq!(
        title.chars().count(),
        41,
        "40 characters and an ellipsis: {title}"
    );
    assert!(title.starts_with("会議メモ: 2026/11/18 <議題>"));
    assert!(title.ends_with('…'));
    let file = editor.doc.suggested_file_name().unwrap();
    assert!(
        file.starts_with("会議メモ 2026 11 18 議題 予算 ・人員 配置"),
        "{file}"
    );
    assert!(file.ends_with(".txt"));
    assert!(!file.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|', '…']));
}
