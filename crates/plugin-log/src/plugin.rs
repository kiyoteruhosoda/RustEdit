//! The log viewer as a plugin: a document kind, its commands and its panel.

use std::any::Any;
use std::path::Path;

use desk_shell::settings::{Settings, ThemeChoice};
use desk_shell::{
    Action as ShellAction, CommandSpec, Cx, DocumentProvider, DocumentView, Event, FileType,
    LoadJob, Plugin, PluginInfo,
};
use eframe::egui;

use crate::app::LineDisplayMode;
use crate::document::{LogDocument, is_project};
use crate::shared::{LogPrefs, SharedLog};
use crate::ui::command_registry::{COMMANDS, menu_of};
use crate::ui::settings_binding;
use desk_ui::icons;

pub const ID: &str = "log";
/// [`DocumentProvider::kind`] of this document.
pub const KIND: &str = "log";

/// Bids on a file. A project always comes here; so does anything that is
/// not comfortable in an editor, by what it is rather than what it is called.
const BID_PROJECT: u8 = 255;
const BID_VIEWER: u8 = 200;
/// Beats the text editor's bid of 1.
const BID_ANY: u8 = 10;

/// How much of a file is read to tell whether it is binary.
const SNIFF_BYTES: usize = 64 * 1024;

/// Which files open here rather than in an editor. A setting, because what
/// counts as a log is the user's call, not a file name's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenRules {
    /// Extensions, lower case and without the dot.
    pub extensions: Vec<String>,
    /// Files at least this large, in MB. 0 turns this off.
    pub large_mb: u64,
    /// Files with NUL bytes that are not UTF-16.
    pub binary: bool,
}

impl Default for OpenRules {
    fn default() -> Self {
        Self {
            extensions: vec!["log".to_string()],
            large_mb: 256,
            binary: true,
        }
    }
}

impl OpenRules {
    /// Why this file belongs in the viewer, if it does.
    pub fn reason(&self, path: &Path) -> Option<&'static str> {
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if !ext.is_empty() && self.extensions.contains(&ext) {
            return Some("extension");
        }
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if self.large_mb > 0 && size >= self.large_mb * 1024 * 1024 {
            return Some("size");
        }
        if self.binary && looks_binary(path) {
            return Some("binary");
        }
        None
    }

    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "extensions": self.extensions,
            "large_mb": self.large_mb,
            "binary": self.binary,
        })
    }

    fn from_json(value: &serde_json::Value) -> Self {
        let mut rules = Self::default();
        if let Some(list) = value.get("extensions").and_then(|v| v.as_array()) {
            rules.extensions = list
                .iter()
                .filter_map(|e| e.as_str())
                .map(normalize_extension)
                .filter(|e| !e.is_empty())
                .collect();
        }
        if let Some(mb) = value.get("large_mb").and_then(|v| v.as_u64()) {
            rules.large_mb = mb;
        }
        if let Some(binary) = value.get("binary").and_then(|v| v.as_bool()) {
            rules.binary = binary;
        }
        rules
    }
}

fn normalize_extension(e: &str) -> String {
    e.trim().trim_start_matches('.').to_lowercase()
}

/// Has NUL bytes near the start and is not UTF-16 (whose ASCII is half NULs).
pub fn looks_binary(path: &Path) -> bool {
    use std::io::Read;
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = Vec::with_capacity(SNIFF_BYTES);
    if file
        .take(SNIFF_BYTES as u64)
        .read_to_end(&mut head)
        .is_err()
    {
        return false;
    }
    if !head.contains(&0) {
        return false;
    }
    !matches!(
        rust_log_view::infra::encoding::detect_encoding(&head),
        rust_log_view::types::FileEncoding::Utf16Le | rust_log_view::types::FileEncoding::Utf16Be
    )
}

struct LogProvider {
    shared: SharedLog,
    rules: std::rc::Rc<std::cell::RefCell<OpenRules>>,
    /// Take every file, for an app whose only document kind this is.
    claim_all: bool,
}

impl DocumentProvider for LogProvider {
    fn kind(&self) -> &'static str {
        KIND
    }

    fn bid(&self, path: &Path) -> u8 {
        if is_project(path) {
            BID_PROJECT
        } else if self.rules.borrow().reason(path).is_some() {
            BID_VIEWER
        } else if self.claim_all {
            BID_ANY
        } else {
            0
        }
    }

    /// Nothing slow here: the tab shows its own progress while it indexes.
    fn load(&self, path: &Path) -> LoadJob {
        let path = path.to_path_buf();
        Box::new(move || {
            let loaded: Box<dyn Any + Send> = Box::new(path);
            Ok(loaded)
        })
    }

    fn finish(&self, loaded: Box<dyn Any + Send>) -> Box<dyn DocumentView> {
        let path = loaded
            .downcast::<std::path::PathBuf>()
            .map(|p| *p)
            .unwrap_or_default();
        Box::new(LogDocument::new(path, self.shared.clone()))
    }

    fn file_types(&self) -> Vec<FileType> {
        let rules = self.rules.borrow();
        let mut types = Vec::new();
        if !rules.extensions.is_empty() {
            let exts: Vec<&str> = rules.extensions.iter().map(String::as_str).collect();
            types.push(FileType::new("Log files", &exts));
        }
        types.push(FileType::new("RustLogView project", &["rlvp"]));
        types
    }
}

pub struct LogPlugin {
    shared: SharedLog,
    claim_all: bool,
    rules: std::rc::Rc<std::cell::RefCell<OpenRules>>,
    /// The extension list as typed, so a half-typed entry is not lost.
    extensions_text: String,
}

impl LogPlugin {
    pub fn new(shared: SharedLog, claim_all: bool) -> Self {
        let rules = OpenRules::default();
        Self {
            shared,
            claim_all,
            extensions_text: rules.extensions.join(", "),
            rules: std::rc::Rc::new(std::cell::RefCell::new(rules)),
        }
    }
}

/// The plugins that make up the log viewer. `claim_all` is for an app with no
/// other document kind; beside an editor it takes logs and very large files.
pub fn plugins(claim_all: bool) -> Vec<Box<dyn Plugin>> {
    vec![Box::new(LogPlugin::new(LogPrefs::load(), claim_all))]
}

/// Whether this machine has settings from when the log viewer was its own app.
pub fn has_old_settings() -> bool {
    settings_binding::settings_path().exists()
}

/// Theme, font size, window and tabs from the settings file the log viewer
/// kept before there was a shell, for its first run on one.
pub fn shell_settings_from_old_file() -> Settings {
    let old = settings_binding::repository().load();
    let mut settings = Settings {
        theme: match old.view.theme.as_str() {
            "dark" => ThemeChoice::Dark,
            "light" => ThemeChoice::Light,
            _ => ThemeChoice::System,
        },
        font_size: old.view.sanitized_font_size(),
        recent_files: old.recent_files.clone(),
        reopen_tabs: old.restore_tabs,
        open_tabs: old.open_tabs.clone(),
        show_whitespace: old.view.show_whitespace,
        show_line_endings: old.view.show_newline_symbols,
        show_control_chars: old.view.show_control_chars,
        show_invalid_bytes: old.view.show_non_printable,
        ..Settings::default()
    };
    let window = old.window.sanitized();
    settings.window_size = (window.width, window.height);
    settings
}

impl Plugin for LogPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: ID,
            name: "Log viewing",
            description: "Opens logs, binary files and very large files read-only, without loading them into memory. Off: every file opens as text.",
            default_enabled: true,
            required: false,
        }
    }

    fn providers(&mut self) -> Vec<Box<dyn DocumentProvider>> {
        vec![Box::new(LogProvider {
            shared: self.shared.clone(),
            rules: self.rules.clone(),
            claim_all: self.claim_all,
        })]
    }

    fn commands(&self) -> Vec<CommandSpec> {
        let mut commands: Vec<CommandSpec> = COMMANDS
            .iter()
            .map(|c| {
                let spec = CommandSpec::new(c.id, c.title).menu(menu_of(c.category));
                let spec = match log_icon(c.id) {
                    Some(icon) => spec.icon(icon),
                    None => spec,
                };
                match c.shortcut {
                    Some(s) => spec.hint(s.display),
                    None => spec,
                }
            })
            .collect();
        commands.push(
            CommandSpec::new("project.open", "Open log project…")
                .menu("File")
                .icon(icons::FOLDER_NOTCH_OPEN),
        );
        commands.push(
            CommandSpec::new("log.open_as_log", "View this file as a log")
                .menu("File")
                .icon(icons::SCROLL),
        );
        commands.push(
            CommandSpec::new("log.wrap", "Wrap long lines")
                .menu("View")
                .icon(icons::ARROW_BEND_DOWN_LEFT)
                .on_toolbar(),
        );
        commands.push(
            CommandSpec::new("log.debug_window", "Debug window")
                .menu("View")
                .icon(icons::BUG),
        );
        commands
    }

    fn is_checked(&self, id: &str, _window: &desk_shell::WindowFlags) -> Option<bool> {
        let prefs = self.shared.borrow();
        let view = &prefs.view;
        match id {
            "log.wrap" => Some(view.line_display_mode == LineDisplayMode::Wrapped),
            _ => None,
        }
    }

    fn applies(&self, id: &str, cx: &mut Cx<'_>) -> bool {
        match id {
            "project.open" => true,
            // Anything with a file behind it that is not already a log.
            "log.open_as_log" => {
                cx.document_path().is_some() && cx.document::<LogDocument>().is_none()
            }
            _ => cx.document::<LogDocument>().is_some(),
        }
    }

    fn run_command(&mut self, id: &str, cx: &mut Cx<'_>) {
        match id {
            "log.open_as_log" => {
                if let Some(path) = cx.document_path().map(Path::to_path_buf) {
                    cx.actions
                        .push(ShellAction::OpenPathAs { path, kind: KIND });
                }
            }
            "project.open" => {
                if let Some(path) = rfd::FileDialog::new()
                    .add_filter("RustLogView project", &["rlvp"])
                    .pick_file()
                {
                    cx.actions.push(ShellAction::OpenPath(path));
                }
            }
            "log.wrap" => {
                let mut prefs = self.shared.borrow_mut();
                let mode = &mut prefs.view.line_display_mode;
                *mode = match *mode {
                    LineDisplayMode::Wrapped => LineDisplayMode::NoWrap,
                    LineDisplayMode::NoWrap => LineDisplayMode::Wrapped,
                };
            }
            _ => {
                let mut actions = desk_shell::Actions::default();
                if let Some(doc) = cx.document::<LogDocument>() {
                    doc.execute(id, &mut actions);
                }
                cx.actions.absorb(actions);
            }
        }
    }

    fn on_event(&mut self, event: Event, cx: &mut Cx<'_>) {
        if let Event::DisplayChanged(display) = event {
            let mut prefs = self.shared.borrow_mut();
            prefs.view.render_config.show_whitespace = display.whitespace;
            prefs.view.render_config.show_newline_symbols = display.line_endings;
            prefs.view.render_config.show_control_chars = display.control_chars;
            prefs.view.view_settings.show_non_printable = display.invalid_bytes;
        }
        // The panel is how a log is searched, so it comes back with the tab.
        if event == Event::ActiveDocumentChanged && cx.document::<LogDocument>().is_some() {
            cx.actions.push(ShellAction::ShowPanel(ID));
        }
    }

    fn panel_title(&self) -> Option<&str> {
        Some("Search")
    }

    fn panel_applies(&self, cx: &mut Cx<'_>) -> bool {
        cx.document::<LogDocument>().is_some()
    }

    fn show_panel(&mut self, ui: &mut egui::Ui, cx: &mut Cx<'_>) {
        let mut actions = desk_shell::Actions::default();
        if let Some(doc) = cx.document::<LogDocument>() {
            doc.show_search_panel(ui, &mut actions);
        }
        cx.actions.absorb(actions);
    }

    fn has_settings(&self) -> bool {
        true
    }

    fn show_settings(&mut self, ui: &mut egui::Ui, _cx: &mut Cx<'_>) {
        let p = desk_ui::Palette::for_ui(ui);
        ui.colored_label(
            p.ink_dim,
            "Read-only, never loaded whole: for logs, binary files and very large files.",
        );
        let mut rules = self.rules.borrow_mut();
        egui::Grid::new("log_open_rules")
            .num_columns(2)
            .spacing([18.0, 9.0])
            .show(ui, |ui| {
                ui.label("Open here");
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label("Extensions");
                        let edit = ui.add(
                            egui::TextEdit::singleline(&mut self.extensions_text)
                                .desired_width(140.0)
                                .hint_text("log, out"),
                        );
                        if edit.changed() {
                            rules.extensions = self
                                .extensions_text
                                .split(',')
                                .map(normalize_extension)
                                .filter(|e| !e.is_empty())
                                .collect();
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("Files of");
                        ui.add(
                            egui::DragValue::new(&mut rules.large_mb)
                                .range(0..=1_000_000)
                                .suffix(" MB"),
                        );
                        ui.label("or more");
                    });
                    ui.checkbox(&mut rules.binary, "Binary files (with NUL bytes)");
                });
                ui.end_row();
            });
        drop(rules);
        crate::ui::settings_window::show(ui, &mut self.shared.borrow_mut());
    }

    fn load_state(&mut self, state: &serde_json::Value) {
        if let Some(open) = state.get("open") {
            let rules = OpenRules::from_json(open);
            self.extensions_text = rules.extensions.join(", ");
            *self.rules.borrow_mut() = rules;
        }
    }

    fn save_state(&self) -> Option<serde_json::Value> {
        // Kept in its own file, which predates the shell: nobody's settings
        // are lost by moving onto it. The shell's own `settings` keep the rest.
        let _ = self.shared.borrow().save();
        Some(serde_json::json!({ "open": self.rules.borrow().to_json() }))
    }
}

/// The toolbar picture of a log command.
fn log_icon(id: &str) -> Option<&'static str> {
    Some(match id {
        "view.log" => icons::SCROLL,
        "view.search" => icons::LIST_MAGNIFYING_GLASS,
        "view.table" => icons::TABLE,
        "search.next" => icons::CARET_DOWN,
        "search.prev" => icons::CARET_UP,
        "search.cancel" => icons::STOP_CIRCLE,
        "find.next_hidden_bytes" => icons::EYE,
        "search.focus" => icons::MAGNIFYING_GLASS,
        "filter.apply" => icons::FUNNEL,
        "filter.undo" => icons::FUNNEL_X,
        "dsl.execute" => icons::PLAY,
        "log.jump" => icons::HASH,
        "bookmark.toggle" => icons::BOOKMARK_SIMPLE,
        "bookmark.next" => icons::ARROW_LINE_DOWN,
        "bookmark.prev" => icons::ARROW_LINE_UP,
        "bookmark.clear" => icons::BROOM,
        "project.save" => icons::FLOPPY_DISK,
        "file.reopen_encoding" => icons::TEXT_AA,
        "file.follow_tail" => icons::ARROW_CIRCLE_DOWN,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(claim_all: bool) -> LogProvider {
        LogProvider {
            shared: std::rc::Rc::new(std::cell::RefCell::new(LogPrefs::from_document(
                Default::default(),
            ))),
            rules: Default::default(),
            claim_all,
        }
    }

    #[test]
    fn bids_leave_ordinary_text_to_an_editor() {
        let p = provider(false);
        assert_eq!(p.bid(Path::new("a.rlvp")), BID_PROJECT);
        assert_eq!(p.bid(Path::new("a.LOG")), BID_VIEWER);
        assert_eq!(p.bid(Path::new("no-such-notes.txt")), 0);
        assert_eq!(provider(true).bid(Path::new("no-such-notes.txt")), BID_ANY);
    }

    #[test]
    fn what_a_file_is_decides_not_only_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let rules = OpenRules::default();
        let binary = dir.path().join("data.bin");
        std::fs::write(&binary, b"ELF\x00\x01\x02 header").unwrap();
        assert_eq!(rules.reason(&binary), Some("binary"));

        // UTF-16 is half NULs and still text.
        let utf16 = dir.path().join("wide.txt");
        let bytes: Vec<u8> = "plain text in utf-16"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        std::fs::write(&utf16, bytes).unwrap();
        assert_eq!(rules.reason(&utf16), None);

        let text = dir.path().join("notes.txt");
        std::fs::write(&text, "hello").unwrap();
        assert_eq!(rules.reason(&text), None);

        let custom = OpenRules {
            extensions: vec!["txt".into()],
            large_mb: 0,
            binary: false,
        };
        assert_eq!(custom.reason(&text), Some("extension"));
        assert_eq!(custom.reason(&binary), None);
    }

    #[test]
    fn open_rules_survive_their_settings_round_trip() {
        let rules = OpenRules {
            extensions: vec!["log".into(), "out".into()],
            large_mb: 64,
            binary: false,
        };
        assert_eq!(OpenRules::from_json(&rules.to_json()), rules);
        let typed = serde_json::json!({ "extensions": [" .LOG ", ""] });
        assert_eq!(OpenRules::from_json(&typed).extensions, ["log"]);
    }

    #[test]
    fn every_command_id_is_unique() {
        let plugin = LogPlugin::new(
            std::rc::Rc::new(std::cell::RefCell::new(LogPrefs::from_document(
                Default::default(),
            ))),
            true,
        );
        let mut ids: Vec<String> = plugin.commands().into_iter().map(|c| c.id).collect();
        let total = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), total);
    }
}
