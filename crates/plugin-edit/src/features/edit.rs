//! The text document kind and the commands that act directly on it.

use std::any::Any;
use std::path::Path;

use desk_shell::{
    CONTEXT_MENU, CommandSpec, Cx, DocumentProvider, DocumentView, Event, FileType, LoadJob,
    Plugin, PluginInfo,
};
use edicore_view::ViewCommand;
use serde_json::json;

use crate::document::{LoadedText, TextDocument, load_file, text_files};
use crate::shared::{Shared, WRAP_FLAG};

/// Past this, a rope and its layout do not fit comfortably in memory. Reading
/// such a file is the log viewer's job, which never loads it whole.
const MAX_OPEN_BYTES: u64 = 1024 * 1024 * 1024;

/// [`DocumentProvider::kind`] of this document.
pub const KIND: &str = "text";

pub struct EditPlugin {
    shared: Shared,
}

impl EditPlugin {
    pub fn new(shared: Shared) -> Self {
        Self { shared }
    }
}

struct TextProvider {
    shared: Shared,
}

impl DocumentProvider for TextProvider {
    fn kind(&self) -> &'static str {
        KIND
    }

    fn bid(&self, _path: &Path) -> u8 {
        // Anything is text if nobody better claims it.
        1
    }

    fn load(&self, path: &Path) -> LoadJob {
        let path = path.to_path_buf();
        Box::new(move || {
            let size = std::fs::metadata(&path).map_err(|e| e.to_string())?.len();
            if size > MAX_OPEN_BYTES {
                return Err(format!(
                    "the file is {} MB, more than can be edited in memory",
                    size / (1024 * 1024)
                ));
            }
            let loaded: Box<dyn Any + Send> = Box::new(load_file(&path)?);
            Ok(loaded)
        })
    }

    fn finish(&self, loaded: Box<dyn Any + Send>) -> Box<dyn DocumentView> {
        match loaded.downcast::<LoadedText>() {
            Ok(loaded) => Box::new(TextDocument::from_loaded(*loaded, self.shared.clone())),
            // Only this provider's `load` feeds this `finish`.
            Err(_) => Box::new(TextDocument::empty("Untitled", self.shared.clone())),
        }
    }

    fn file_types(&self) -> Vec<FileType> {
        vec![text_files()]
    }

    fn can_create(&self) -> bool {
        true
    }

    fn new_empty(&self, title: &str) -> Option<Box<dyn DocumentView>> {
        Some(Box::new(TextDocument::empty(title, self.shared.clone())))
    }

    fn new_with_text(&self, title: &str, text: &str) -> Option<Box<dyn DocumentView>> {
        Some(Box::new(TextDocument::from_text(
            title,
            text,
            self.shared.clone(),
        )))
    }
}

impl Plugin for EditPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "edit",
            name: "Text editing",
            description: "Opens files as editable text.",
            default_enabled: true,
            required: true,
        }
    }

    fn providers(&mut self) -> Vec<Box<dyn DocumentProvider>> {
        vec![Box::new(TextProvider {
            shared: self.shared.clone(),
        })]
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![
            CommandSpec::new("edit.undo", "Undo")
                .icon(desk_ui::icons::ARROW_U_UP_LEFT)
                .on_toolbar()
                .menu("Edit")
                .hint("Ctrl+Z"),
            CommandSpec::new("edit.redo", "Redo")
                .icon(desk_ui::icons::ARROW_U_UP_RIGHT)
                .on_toolbar()
                .menu("Edit")
                .hint("Ctrl+Y"),
            CommandSpec::new("edit.cut", "Cut")
                .icon(desk_ui::icons::SCISSORS)
                .menu("Edit")
                .hint("Ctrl+X"),
            CommandSpec::new("edit.copy", "Copy")
                .icon(desk_ui::icons::COPY)
                .menu("Edit")
                .hint("Ctrl+C"),
            CommandSpec::new("edit.paste", "Paste")
                .icon(desk_ui::icons::CLIPBOARD)
                .menu("Edit")
                .hint("Ctrl+V"),
            CommandSpec::new("edit.select_all", "Select all")
                .icon(desk_ui::icons::SELECTION_ALL)
                .menu("Edit")
                .hint("Ctrl+A"),
            CommandSpec::new("edit.context.cut", "Cut").menu(CONTEXT_MENU),
            CommandSpec::new("edit.context.copy", "Copy").menu(CONTEXT_MENU),
            CommandSpec::new("edit.context.paste", "Paste").menu(CONTEXT_MENU),
            CommandSpec::new("edit.wrap", "Wrap long lines")
                .icon(desk_ui::icons::ARROW_BEND_DOWN_LEFT)
                .on_toolbar()
                .menu("View"),
            CommandSpec::new("edit.open_as_text", "Edit this file as text")
                .icon(desk_ui::icons::FILE_TEXT)
                .menu("File"),
        ]
    }

    fn applies(&self, id: &str, cx: &mut Cx<'_>) -> bool {
        if id == "edit.open_as_text" {
            // Anything with a file behind it that is not already text.
            return cx.document_path().is_some() && cx.document::<TextDocument>().is_none();
        }
        cx.document::<TextDocument>().is_some()
    }

    fn can_run(&self, id: &str, cx: &mut Cx<'_>) -> bool {
        let Some(doc) = cx.document::<TextDocument>() else {
            return true;
        };
        let text = doc.view().document();
        match id {
            "edit.undo" => text.can_undo(),
            "edit.redo" => text.can_redo(),
            _ => true,
        }
    }

    fn is_checked(&self, id: &str, window: &desk_shell::WindowFlags) -> Option<bool> {
        (id == "edit.wrap").then(|| self.shared.borrow().wraps_in(window))
    }

    fn run_command(&mut self, id: &str, cx: &mut Cx<'_>) {
        if id == "edit.open_as_text" {
            if let Some(path) = cx.document_path().map(Path::to_path_buf) {
                cx.actions
                    .push(desk_shell::Action::OpenPathAs { path, kind: KIND });
            }
            return;
        }
        let command = match id {
            "edit.undo" => ViewCommand::Undo,
            "edit.redo" => ViewCommand::Redo,
            "edit.cut" | "edit.context.cut" => ViewCommand::Cut,
            "edit.copy" | "edit.context.copy" => ViewCommand::Copy,
            "edit.select_all" => ViewCommand::SelectAll,
            "edit.paste" | "edit.context.paste" => {
                // The OS clipboard comes back as a paste event for the document.
                if let Some(ctx) = &self.shared.borrow().ctx {
                    ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
                }
                cx.actions.push(desk_shell::Action::FocusDocument);
                return;
            }
            "edit.wrap" => {
                // This window only; the next run starts with this choice.
                let mut shared = self.shared.borrow_mut();
                let wrap = !shared.wraps_in(cx.actions.window());
                cx.actions.set_window_flag(WRAP_FLAG, wrap);
                shared.last_wrap = wrap;
                return;
            }
            _ => return,
        };
        if let Some(doc) = cx.document::<TextDocument>() {
            doc.exec(&command);
        }
        cx.actions.push(desk_shell::Action::FocusDocument);
    }

    fn on_event(&mut self, event: Event, _cx: &mut Cx<'_>) {
        if let Event::ThemeChanged { dark } = event {
            self.shared.borrow_mut().set_dark(dark);
        }
    }

    fn save_state(&self) -> Option<serde_json::Value> {
        let shared = self.shared.borrow();
        Some(json!({ "wrap": shared.last_wrap, "tab_width": shared.tab_width }))
    }

    fn load_state(&mut self, state: &serde_json::Value) {
        let mut shared = self.shared.borrow_mut();
        if let Some(wrap) = state.get("wrap").and_then(|v| v.as_bool()) {
            shared.wrap = wrap;
            shared.last_wrap = wrap;
        }
        if let Some(width) = state.get("tab_width").and_then(|v| v.as_u64()) {
            shared.tab_width = u32::try_from(width).unwrap_or(4).clamp(1, 16);
        }
    }
}
