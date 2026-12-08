//! Unsaved work survives a crash: every unsaved document is copied to the
//! recovery folder shortly after it changes. This is the app's only
//! automatic saving: a file itself is written only when the user saves it.
//! On the next start after a crash or an unexpected end, the app asks
//! whether to restore what it left; restored documents come back unsaved.
//!
//! Untitled tabs also survive closing the window: closing does not ask about
//! them, and they come back as they were. Anything else unsaved is asked
//! about first, so a normal exit keeps nothing of it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use desk_shell::{Action, Actions, CommandSpec, Cx, DocumentView, Plugin, PluginInfo};
use desk_ui::theme::{self, format_count};

use crate::document::{RecoverySnapshot, TextDocument};
use crate::shared::Shared;

const ID: &str = "recovery";
const RESTORE: &str = "recovery.restore";
const DISCARD: &str = "recovery.discard";
/// Files named in "Restore?"; the rest are counted.
const MAX_LISTED: usize = 8;
/// A copy is taken once the typing pauses for this long, not per keystroke.
const SETTLE: Duration = Duration::from_secs(1);

pub struct RecoveryPlugin {
    dir: PathBuf,
    shared: Shared,
    /// Document version last written, by recovery id.
    written: HashMap<String, u64>,
    /// When each document was first seen changed since its last copy.
    changed_at: HashMap<String, (u64, Instant)>,
    /// The copies from earlier sessions have been looked at.
    restored: bool,
    /// Copies left by a crash or an unexpected end, waiting for the user to
    /// say whether to restore them.
    offered: Vec<RecoverySnapshot>,
}

impl RecoveryPlugin {
    pub fn new(dir: PathBuf, shared: Shared) -> Self {
        Self {
            dir,
            shared,
            written: HashMap::new(),
            changed_at: HashMap::new(),
            restored: false,
            offered: Vec::new(),
        }
    }

    /// Copies a crash left, waiting on "Restore?".
    pub fn offered(&self) -> &[RecoverySnapshot] {
        &self.offered
    }

    fn reopen(&mut self, copies: Vec<RecoverySnapshot>, actions: &mut Actions) {
        for copy in copies {
            // Already has a copy on disk at this point: nothing new to write.
            self.written.insert(copy.id.clone(), 0);
            let doc = TextDocument::recovered(copy, self.shared.clone());
            actions.push(Action::AddDocument(Box::new(doc)));
        }
    }

    /// The answer to "Restore?": reopen the copies as unsaved tabs, or
    /// delete them.
    fn answer(&mut self, restore: bool, actions: &mut Actions) {
        let copies = std::mem::take(&mut self.offered);
        if restore {
            let count = copies.len();
            self.reopen(copies, actions);
            actions.info(match count {
                1 => "Restored 1 unsaved document".to_string(),
                n => format!("Restored {} unsaved documents", format_count(n as u64)),
            });
        } else {
            for copy in copies {
                let _ = std::fs::remove_file(self.file(&copy.id));
            }
        }
    }

    /// Kept by the open workspace instead.
    fn held(&self, id: &str) -> bool {
        self.shared.borrow().workspace_held.contains(id)
    }

    fn file(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }
}

/// An untitled tab with something in it: kept across closing the window.
/// One emptied again has nothing worth bringing back.
fn kept_on_exit(doc: &TextDocument) -> Option<RecoverySnapshot> {
    if doc.path().is_some() {
        return None;
    }
    doc.recovery_snapshot().filter(|s| !s.text.is_empty())
}

/// The copies in `dir`, oldest first. Unreadable ones are skipped, not deleted:
/// they may still be worth something to whoever opens them by hand.
pub fn read_copies(dir: &Path) -> Vec<RecoverySnapshot> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut copies: Vec<(std::time::SystemTime, RecoverySnapshot)> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .filter_map(|p| {
            let modified = std::fs::metadata(&p).and_then(|m| m.modified()).ok()?;
            let bytes = std::fs::read(&p).ok()?;
            Some((modified, serde_json::from_slice(&bytes).ok()?))
        })
        .collect();
    copies.sort_by_key(|(modified, _)| *modified);
    copies.into_iter().map(|(_, c)| c).collect()
}

fn write_copy(path: &Path, snapshot: &RecoverySnapshot) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let bytes = serde_json::to_vec(snapshot).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

impl Plugin for RecoveryPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: ID,
            name: "Recovery",
            description: "Keeps a copy of unsaved changes, and brings them back after a crash.",
            default_enabled: true,
            required: false,
        }
    }

    /// Reopen what the last session left unsaved.
    fn on_enable(&mut self, cx: &mut Cx<'_>) {
        if self.restored {
            return;
        }
        self.restored = true;
        // Untitled tabs kept at the last exit come back as they were; what a
        // crash left waits for the user's answer.
        let (kept, left): (Vec<_>, Vec<_>) =
            read_copies(&self.dir).into_iter().partition(|c| c.kept);
        self.reopen(kept, cx.actions);
        self.offered = left;
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![
            CommandSpec::new(RESTORE, "Restore unsaved documents"),
            CommandSpec::new(DISCARD, "Discard unsaved documents"),
        ]
    }

    fn applies(&self, _id: &str, _cx: &mut Cx<'_>) -> bool {
        !self.offered.is_empty()
    }

    fn run_command(&mut self, id: &str, cx: &mut Cx<'_>) {
        match id {
            RESTORE => self.answer(true, cx.actions),
            DISCARD => self.answer(false, cx.actions),
            _ => {}
        }
    }

    fn on_frame(&mut self, ctx: &egui::Context, cx: &mut Cx<'_>) {
        if self.offered.is_empty() {
            return;
        }
        let mut choice = None;
        egui::Window::new("Unsaved documents")
            .id(egui::Id::unique("recovery.dialog"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 96.0])
            .show(ctx, |ui| {
                ui.label(
                    "RustEdit ended without saving these. Restore them? \
                     They open as unsaved tabs; the files stay as they are until you save.",
                );
                ui.add_space(6.0);
                for copy in self.offered.iter().take(MAX_LISTED) {
                    let place = copy
                        .path
                        .as_ref()
                        .map(|p| p.to_string_lossy().to_string())
                        .unwrap_or_else(|| copy.title.clone());
                    ui.label(format!("• {}", theme::shorten_middle(&place, 72)));
                }
                if self.offered.len() > MAX_LISTED {
                    ui.label(format!(
                        "and {} more",
                        format_count((self.offered.len() - MAX_LISTED) as u64)
                    ));
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add(theme::primary_button(ui, "Restore")).clicked() {
                        choice = Some(true);
                    }
                    if ui
                        .button("Discard")
                        .on_hover_text("Deletes the copies. The files are not touched.")
                        .clicked()
                    {
                        choice = Some(false);
                    }
                });
            });
        if let Some(restore) = choice {
            self.answer(restore, cx.actions);
        }
    }

    fn on_documents(&mut self, docs: &mut [Box<dyn DocumentView>], actions: &mut Actions) {
        let mut live: Vec<String> = Vec::new();
        for doc in docs.iter_mut() {
            let Some(doc) = doc.as_any_mut().downcast_mut::<TextDocument>() else {
                continue;
            };
            let id = doc.recovery_id().to_string();
            if self.held(&id) {
                continue;
            }
            let Some(snapshot) = doc.recovery_snapshot() else {
                continue;
            };
            live.push(id.clone());
            let version = doc.view().document().version();
            if self.written.get(&id) == Some(&version) {
                continue;
            }
            // Wait for a pause: copying a large document on every keystroke
            // would make typing stutter.
            let first_seen = match self.changed_at.get(&id) {
                Some((v, at)) if *v == version => *at,
                _ => {
                    self.changed_at
                        .insert(id.clone(), (version, Instant::now()));
                    continue;
                }
            };
            if first_seen.elapsed() < SETTLE {
                continue;
            }
            match write_copy(&self.file(&id), &snapshot) {
                Ok(()) => {
                    self.written.insert(id, version);
                }
                Err(e) => actions.error(format!("Could not keep a recovery copy: {e}")),
            }
        }
        // Saved, or closed without saving: the copy has done its job.
        let stale: Vec<String> = self
            .written
            .keys()
            .filter(|id| !live.contains(id))
            .cloned()
            .collect();
        for id in stale {
            let _ = std::fs::remove_file(self.file(&id));
            self.written.remove(&id);
            self.changed_at.remove(&id);
        }
    }

    fn keeps_on_exit(&mut self, doc: &mut dyn DocumentView) -> bool {
        doc.as_any_mut()
            .downcast_mut::<TextDocument>()
            .is_some_and(|doc| !self.held(doc.recovery_id()) && kept_on_exit(doc).is_some())
    }

    fn on_shutdown(&mut self, docs: &mut [Box<dyn DocumentView>]) {
        // Written now, whatever the pause: these are the tabs closing did not
        // ask about, and the next start brings them back. In tab order, which
        // is the order they come back in.
        let mut kept: Vec<String> = Vec::new();
        for doc in docs.iter_mut() {
            let Some(doc) = doc.as_any_mut().downcast_mut::<TextDocument>() else {
                continue;
            };
            if self.held(doc.recovery_id()) {
                continue;
            }
            let Some(mut snapshot) = kept_on_exit(doc) else {
                continue;
            };
            snapshot.kept = true;
            if write_copy(&self.file(&snapshot.id), &snapshot).is_ok() {
                kept.push(snapshot.id);
            }
        }
        // Every other unsaved tab was saved or let go before the window could
        // close, so its copy would bring back what the user discarded.
        // Copies still waiting on "Restore?" stay: closing is not an answer.
        kept.extend(self.offered.iter().map(|c| c.id.clone()));
        for copy in read_copies(&self.dir) {
            if !kept.contains(&copy.id) {
                let _ = std::fs::remove_file(self.file(&copy.id));
            }
        }
        self.written.clear();
    }

    fn on_disable(&mut self, _cx: &mut Cx<'_>) {
        for id in self.written.keys() {
            let _ = std::fs::remove_file(self.file(id));
        }
        self.written.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::EditShared;

    fn dirty(text: &str) -> Box<dyn DocumentView> {
        Box::new(TextDocument::from_text(
            "Untitled 1",
            text,
            EditShared::new(),
        ))
    }

    /// Two passes: the first notices the change, the second, after the pause,
    /// writes it.
    fn settle(plugin: &mut RecoveryPlugin, docs: &mut [Box<dyn DocumentView>]) {
        let mut actions = Actions::default();
        plugin.on_documents(docs, &mut actions);
        std::thread::sleep(SETTLE + Duration::from_millis(50));
        plugin.on_documents(docs, &mut actions);
    }

    #[test]
    fn an_unsaved_document_comes_back_after_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let mut docs = vec![dirty("unsaved work\n日本語")];
        let mut first = RecoveryPlugin::new(dir.path().to_path_buf(), EditShared::new());
        settle(&mut first, &mut docs);
        assert_eq!(read_copies(dir.path()).len(), 1);

        // The process dies here: no shutdown. A new one starts.
        drop(first);
        let mut second = RecoveryPlugin::new(dir.path().to_path_buf(), EditShared::new());
        let mut actions = Actions::default();
        second.on_enable(&mut Cx::new(&mut actions, None));
        // Not reopened behind the user's back: it is offered.
        assert!(actions.drain_actions_for_test().is_empty());
        assert_eq!(second.offered().len(), 1);
        assert_eq!(second.offered()[0].text, "unsaved work\n日本語");

        second.run_command(RESTORE, &mut Cx::new(&mut actions, None));
        assert!(second.offered().is_empty());
        let reopened = actions.drain_actions_for_test();
        assert!(matches!(reopened.as_slice(), [Action::AddDocument(_), ..]));
        assert_eq!(read_copies(dir.path()).len(), 1, "kept until saved");
    }

    #[test]
    fn discarding_what_a_crash_left_deletes_the_copies_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut docs = vec![dirty("lost")];
        let mut first = RecoveryPlugin::new(dir.path().to_path_buf(), EditShared::new());
        settle(&mut first, &mut docs);
        drop(first);

        let mut second = RecoveryPlugin::new(dir.path().to_path_buf(), EditShared::new());
        let mut actions = Actions::default();
        second.on_enable(&mut Cx::new(&mut actions, None));
        second.run_command(DISCARD, &mut Cx::new(&mut actions, None));
        assert!(second.offered().is_empty());
        assert!(read_copies(dir.path()).is_empty());
        assert!(
            !actions
                .drain_actions_for_test()
                .iter()
                .any(|a| matches!(a, Action::AddDocument(_)))
        );
    }

    #[test]
    fn closing_before_answering_keeps_what_a_crash_left() {
        let dir = tempfile::tempdir().unwrap();
        let mut docs = vec![dirty("lost")];
        let mut first = RecoveryPlugin::new(dir.path().to_path_buf(), EditShared::new());
        settle(&mut first, &mut docs);
        drop(first);

        let mut second = RecoveryPlugin::new(dir.path().to_path_buf(), EditShared::new());
        let mut actions = Actions::default();
        second.on_enable(&mut Cx::new(&mut actions, None));
        second.on_shutdown(&mut []);
        assert_eq!(read_copies(dir.path()).len(), 1);
    }

    #[test]
    fn a_normal_exit_leaves_nothing_of_what_was_asked_about() {
        let dir = tempfile::tempdir().unwrap();
        let mut docs = vec![dirty("x")];
        let mut plugin = RecoveryPlugin::new(dir.path().to_path_buf(), EditShared::new());
        settle(&mut plugin, &mut docs);
        assert_eq!(read_copies(dir.path()).len(), 1);
        // Let go at the prompt, so it is no longer among the tabs at exit.
        docs.clear();
        plugin.on_shutdown(&mut docs);
        assert!(read_copies(dir.path()).is_empty());
    }

    #[test]
    fn closing_without_saving_drops_the_copy() {
        let dir = tempfile::tempdir().unwrap();
        let mut docs = vec![dirty("x")];
        let mut plugin = RecoveryPlugin::new(dir.path().to_path_buf(), EditShared::new());
        settle(&mut plugin, &mut docs);
        docs.clear();
        plugin.on_documents(&mut docs, &mut Actions::default());
        assert!(read_copies(dir.path()).is_empty());
    }

    #[test]
    fn an_untitled_document_is_kept_across_a_normal_exit() {
        let dir = tempfile::tempdir().unwrap();
        let mut plugin = RecoveryPlugin::new(dir.path().to_path_buf(), EditShared::new());
        // Closed right after typing: no pause, no copy yet.
        let mut docs = vec![dirty("draft\n下書き")];
        assert!(plugin.keeps_on_exit(docs[0].as_mut()));
        plugin.on_shutdown(&mut docs);

        let mut next = RecoveryPlugin::new(dir.path().to_path_buf(), EditShared::new());
        let mut actions = Actions::default();
        next.on_enable(&mut Cx::new(&mut actions, None));
        let copies = read_copies(dir.path());
        assert_eq!(copies.len(), 1);
        assert_eq!(copies[0].text, "draft\n下書き");
        assert_eq!(copies[0].title, "Untitled 1");
        // Kept on purpose: back without a question.
        assert!(next.offered().is_empty());
        assert!(matches!(
            actions.drain_actions_for_test().as_slice(),
            [Action::AddDocument(_), ..]
        ));
    }

    #[test]
    fn an_empty_untitled_document_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let mut plugin = RecoveryPlugin::new(dir.path().to_path_buf(), EditShared::new());
        let mut docs: Vec<Box<dyn DocumentView>> = vec![Box::new(TextDocument::from_text(
            "Untitled 1",
            "",
            EditShared::new(),
        ))];
        assert!(!plugin.keeps_on_exit(docs[0].as_mut()));
        plugin.on_shutdown(&mut docs);
        assert!(read_copies(dir.path()).is_empty());
    }

    #[test]
    fn a_named_file_with_changes_is_still_asked_about() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "old").unwrap();
        let snapshot = RecoverySnapshot {
            id: "abc".into(),
            title: "a.txt".into(),
            path: Some(file),
            encoding: "UTF-8".into(),
            text: "new".into(),
            kept: false,
        };
        let mut docs: Vec<Box<dyn DocumentView>> = vec![Box::new(TextDocument::recovered(
            snapshot,
            EditShared::new(),
        ))];
        let mut plugin = RecoveryPlugin::new(dir.path().join("rec"), EditShared::new());
        assert!(docs[0].is_dirty());
        assert!(!plugin.keeps_on_exit(docs[0].as_mut()));
        settle(&mut plugin, &mut docs);
        plugin.on_shutdown(&mut docs);
        assert!(read_copies(&dir.path().join("rec")).is_empty());
    }

    #[test]
    fn a_saved_document_has_no_copy() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        let mut doc = TextDocument::from_text("a.txt", "x", EditShared::new());
        doc.save(Some(&file)).unwrap();
        let mut docs: Vec<Box<dyn DocumentView>> = vec![Box::new(doc)];
        let mut plugin = RecoveryPlugin::new(dir.path().join("rec"), EditShared::new());
        settle(&mut plugin, &mut docs);
        assert!(read_copies(&dir.path().join("rec")).is_empty());
    }

    #[test]
    fn a_recovered_document_saves_back_to_its_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "old").unwrap();
        let snapshot = RecoverySnapshot {
            id: "abc".into(),
            title: "note.txt".into(),
            path: Some(file.clone()),
            encoding: "UTF-8".into(),
            text: "new".into(),
            kept: false,
        };
        let mut doc = TextDocument::recovered(snapshot, EditShared::new());
        assert!(doc.is_dirty());
        assert_eq!(doc.recovery_id(), "abc");
        doc.save(None).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
    }
}
