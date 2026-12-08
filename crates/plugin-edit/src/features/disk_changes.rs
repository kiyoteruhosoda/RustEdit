//! What happens when another program changes a file that is open.
//!
//! A file with no unsaved changes takes in the new text on its own, as one
//! undo step, so Ctrl+Z still has the old text. A file with unsaved changes
//! asks, once for each change on disk, whether to keep the user's text or
//! take the file's. Nothing writes the file until the user saves it.

use std::collections::HashMap;
use std::time::SystemTime;

use desk_shell::{Actions, CommandSpec, Cx, DocumentView, Plugin, PluginInfo};
use desk_ui::theme;

use crate::document::TextDocument;

const ID: &str = "disk-changes";
pub const KEEP: &str = "disk_changes.keep";
pub const RELOAD: &str = "disk_changes.reload";

#[derive(Default)]
pub struct DiskChangesPlugin {
    /// The change on disk each document last failed to read, so a file that
    /// is still being written is reported once and not every second.
    failed: HashMap<String, SystemTime>,
}

impl DiskChangesPlugin {
    pub fn new() -> Self {
        Self::default()
    }
}

/// The active document, when it has a question waiting.
fn asking<'a>(cx: &'a mut Cx<'_>) -> Option<&'a mut TextDocument> {
    cx.document::<TextDocument>()
        .filter(|doc| doc.disk_question().is_some() && doc.is_dirty())
}

/// Apply the user's answer to the question `cx`'s active document is asking.
fn answer(keep: bool, cx: &mut Cx<'_>) {
    let Some(doc) = cx.document::<TextDocument>() else {
        return;
    };
    if doc.disk_question().is_none() {
        return;
    }
    if keep {
        doc.keep_over_disk();
        return;
    }
    let title = doc.title();
    match doc.take_disk_version() {
        Ok(()) => cx.actions.info(format!(
            "{title} was reloaded. Ctrl+Z brings your changes back."
        )),
        Err(e) => cx.actions.error(format!("Could not reload {title}: {e}")),
    }
}

impl Plugin for DiskChangesPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: ID,
            name: "Changes on disk",
            description: "Reloads a file another program changed. With unsaved changes, asks whether to keep them or reload.",
            default_enabled: true,
            required: false,
        }
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![
            CommandSpec::new(KEEP, "Keep my changes"),
            CommandSpec::new(RELOAD, "Discard my changes and reload"),
        ]
    }

    fn applies(&self, _id: &str, cx: &mut Cx<'_>) -> bool {
        asking(cx).is_some()
    }

    fn run_command(&mut self, id: &str, cx: &mut Cx<'_>) {
        answer(id == KEEP, cx);
    }

    fn on_documents(&mut self, docs: &mut [Box<dyn DocumentView>], actions: &mut Actions) {
        for doc in docs.iter_mut() {
            let Some(text) = doc.as_any_mut().downcast_mut::<TextDocument>() else {
                continue;
            };
            let Some(mtime) = text.disk_change() else {
                continue;
            };
            if text.is_dirty() {
                if text.disk_question() != Some(mtime) {
                    text.ask_about_disk_change(mtime);
                }
                continue;
            }
            match text.take_disk_version() {
                Ok(()) => {
                    self.failed.remove(text.recovery_id());
                    actions.info(format!(
                        "{} changed on disk and was reloaded.",
                        text.title()
                    ));
                }
                // Often a program still writing it: try again next time, and
                // say so once for this change.
                Err(e) => {
                    if self.failed.insert(text.recovery_id().to_string(), mtime) != Some(mtime) {
                        actions.error(format!("Could not reload {}: {e}", text.title()));
                    }
                }
            }
        }
    }

    fn on_frame(&mut self, ctx: &egui::Context, cx: &mut Cx<'_>) {
        let Some(name) = asking(cx).map(|doc| doc.title()) else {
            return;
        };
        let mut choice = None;
        egui::Window::new("File changed on disk")
            .id(egui::Id::unique("disk_changes.dialog"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 96.0])
            .show(ctx, |ui| {
                ui.label(format!(
                    "{name} was changed by another program. You have unsaved changes here."
                ));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(theme::primary_button(ui, "Keep my changes"))
                        .on_hover_text("Your text stays. Saving writes it over the file.")
                        .clicked()
                    {
                        choice = Some(true);
                    }
                    if ui
                        .button("Discard my changes and reload")
                        .on_hover_text("Shows the file as it is now. Ctrl+Z brings your text back.")
                        .clicked()
                    {
                        choice = Some(false);
                    }
                });
            });
        if let Some(keep) = choice {
            answer(keep, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::load_file;
    use crate::shared::EditShared;
    use edicore_view::ViewCommand;
    use std::path::Path;
    use std::time::Duration;

    fn opened(path: &Path) -> Box<dyn DocumentView> {
        Box::new(TextDocument::from_loaded(
            load_file(path).unwrap(),
            EditShared::new(),
        ))
    }

    fn text(doc: &mut Box<dyn DocumentView>) -> &mut TextDocument {
        doc.as_any_mut().downcast_mut::<TextDocument>().unwrap()
    }

    fn content(doc: &mut Box<dyn DocumentView>) -> String {
        text(doc).view().document().to_string()
    }

    /// Change the file the way another program would, with a later time.
    fn change_on_disk(path: &Path, content: &str) {
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(path, content).unwrap();
        let later = SystemTime::now() + Duration::from_secs(2);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(later)
            .unwrap();
    }

    fn run(plugin: &mut DiskChangesPlugin, docs: &mut [Box<dyn DocumentView>]) -> Vec<String> {
        let mut actions = Actions::default();
        plugin.on_documents(docs, &mut actions);
        actions.drain_for_test()
    }

    fn command(plugin: &mut DiskChangesPlugin, id: &str, doc: &mut Box<dyn DocumentView>) {
        let mut actions = Actions::default();
        let mut cx = Cx::new(&mut actions, Some(doc));
        assert!(plugin.applies(id, &mut cx), "{id} should be on offer");
        plugin.run_command(id, &mut cx);
    }

    #[test]
    fn an_unchanged_file_takes_in_the_new_text_and_undo_brings_the_old_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "old\n").unwrap();
        let mut docs = vec![opened(&path)];
        change_on_disk(&path, "new\n");

        let mut plugin = DiskChangesPlugin::new();
        let notices = run(&mut plugin, &mut docs);
        assert!(
            notices.iter().any(|n| n.contains("reloaded")),
            "{notices:?}"
        );
        assert_eq!(content(&mut docs[0]), "new\n");
        assert!(!docs[0].is_dirty());

        text(&mut docs[0]).exec(&ViewCommand::Undo);
        assert_eq!(content(&mut docs[0]), "old\n");
        assert!(docs[0].is_dirty(), "the old text is not what is on disk");
    }

    #[test]
    fn unsaved_changes_wait_for_an_answer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "x").unwrap();
        let mut docs = vec![opened(&path)];
        text(&mut docs[0]).exec(&ViewCommand::InsertText("mine ".into()));
        change_on_disk(&path, "theirs");

        let mut plugin = DiskChangesPlugin::new();
        run(&mut plugin, &mut docs);
        assert!(text(&mut docs[0]).disk_question().is_some());
        assert_eq!(content(&mut docs[0]), "mine x");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "theirs");
    }

    #[test]
    fn keeping_my_changes_asks_no_more_and_lets_saving_write_over_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "x").unwrap();
        let mut docs = vec![opened(&path)];
        text(&mut docs[0]).exec(&ViewCommand::InsertText("mine ".into()));
        change_on_disk(&path, "theirs");
        let mut plugin = DiskChangesPlugin::new();
        run(&mut plugin, &mut docs);

        command(&mut plugin, KEEP, &mut docs[0]);
        assert!(text(&mut docs[0]).disk_question().is_none());
        assert_eq!(content(&mut docs[0]), "mine x");
        assert!(docs[0].is_dirty());
        run(&mut plugin, &mut docs);
        assert!(
            text(&mut docs[0]).disk_question().is_none(),
            "the same change is not asked about twice"
        );
        assert!(
            text(&mut docs[0]).disk_change().is_none(),
            "the change on disk counts as seen: saving writes over it"
        );

        // Undoing every edit still leaves text that differs from the file.
        text(&mut docs[0]).exec(&ViewCommand::Undo);
        assert!(docs[0].is_dirty());

        // A further change is a new question.
        change_on_disk(&path, "theirs again");
        run(&mut plugin, &mut docs);
        assert!(text(&mut docs[0]).disk_question().is_some());
    }

    #[test]
    fn discarding_my_changes_shows_the_file_and_undo_brings_them_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "x").unwrap();
        let mut docs = vec![opened(&path)];
        text(&mut docs[0]).exec(&ViewCommand::InsertText("mine ".into()));
        change_on_disk(&path, "theirs");
        let mut plugin = DiskChangesPlugin::new();
        run(&mut plugin, &mut docs);

        command(&mut plugin, RELOAD, &mut docs[0]);
        assert_eq!(content(&mut docs[0]), "theirs");
        assert!(!docs[0].is_dirty());
        assert!(text(&mut docs[0]).disk_question().is_none());

        text(&mut docs[0]).exec(&ViewCommand::Undo);
        assert_eq!(content(&mut docs[0]), "mine x");
    }

    #[test]
    fn no_question_is_on_offer_without_a_change_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "x").unwrap();
        let mut docs = vec![opened(&path)];
        text(&mut docs[0]).exec(&ViewCommand::InsertText("mine ".into()));
        let mut plugin = DiskChangesPlugin::new();
        run(&mut plugin, &mut docs);
        let mut actions = Actions::default();
        let mut cx = Cx::new(&mut actions, Some(&mut docs[0]));
        assert!(!plugin.applies(KEEP, &mut cx));
    }
}
