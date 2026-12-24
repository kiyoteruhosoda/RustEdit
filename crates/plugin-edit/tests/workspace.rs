//! Workspaces: untitled tabs kept as files in the workspace folder, and the
//! tab list kept in its `.rews` file.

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

use desk_shell::{Action, Actions, Cx, DocumentView, Plugin};
use plugin_edit::document::TextDocument;
use plugin_edit::features::recovery::RecoveryPlugin;
use plugin_edit::features::workspace::{Tab, WorkspaceFile, WorkspacePlugin};
use plugin_edit::shared::{EditShared, Shared};

fn untitled(shared: &Shared, n: usize, text: &str) -> Box<dyn DocumentView> {
    Box::new(TextDocument::from_text(
        &format!("Untitled {n}"),
        text,
        shared.clone(),
    ))
}

fn text_of(doc: &mut Box<dyn DocumentView>) -> &mut TextDocument {
    doc.as_any_mut().downcast_mut::<TextDocument>().unwrap()
}

fn rews(dir: &Path) -> PathBuf {
    let name = dir.file_name().unwrap().to_string_lossy().to_string();
    dir.join(format!("{name}.rews"))
}

/// A workspace made in a fresh folder, and the folder.
fn workspace() -> (tempfile::TempDir, PathBuf, Shared, WorkspacePlugin) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("notes");
    let shared = EditShared::new();
    let mut plugin = WorkspacePlugin::new(shared.clone());
    let mut actions = Actions::default();
    plugin.create_in(&dir, &mut actions);
    assert_eq!(plugin.active(), Some(rews(&dir).as_path()));
    (tmp, dir, shared, plugin)
}

#[test]
fn creating_a_workspace_writes_its_file_into_the_folder() {
    let (_tmp, dir, _shared, plugin) = workspace();
    let file = WorkspaceFile::load(&rews(&dir)).unwrap();
    assert!(file.tabs.is_empty());
    assert_eq!(plugin.active().unwrap().extension().unwrap(), "rews");
}

#[test]
fn an_untitled_tab_is_written_into_the_folder_under_its_tab_name() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    let mut docs = vec![untitled(&shared, 1, "Shopping: list\nmilk\n")];
    // The tab shows "Shopping: list"; ':' cannot be in a Windows file name.
    plugin.on_shutdown(&mut docs);
    let file = dir.join("Shopping list.txt");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "Shopping: list\nmilk\n"
    );
    let listed = WorkspaceFile::load(&rews(&dir)).unwrap();
    assert_eq!(
        listed.tabs,
        vec![Tab::Untitled("Shopping list.txt".to_string())]
    );
    // Still untitled and unsaved: only an explicit save gives it a file.
    assert!(docs[0].path().is_none());
    assert!(docs[0].is_dirty());
}

#[test]
fn an_untitled_tab_is_written_after_typing_pauses() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    let mut docs = vec![untitled(&shared, 1, "draft")];
    let mut actions = Actions::default();
    plugin.on_documents(&mut docs, &mut actions);
    assert!(!dir.join("draft.txt").exists(), "not on every keystroke");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    plugin.on_documents(&mut docs, &mut actions);
    assert_eq!(
        std::fs::read_to_string(dir.join("draft.txt")).unwrap(),
        "draft"
    );
}

#[test]
fn the_file_follows_the_tab_name() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    let mut docs = vec![untitled(&shared, 1, "first idea")];
    plugin.on_shutdown(&mut docs);
    assert!(dir.join("first idea.txt").exists());

    text_of(&mut docs[0]).replace_all_text("better idea\nbody");
    plugin.on_shutdown(&mut docs);
    assert!(!dir.join("first idea.txt").exists());
    assert_eq!(
        std::fs::read_to_string(dir.join("better idea.txt")).unwrap(),
        "better idea\nbody"
    );
}

#[test]
fn a_file_already_in_the_folder_is_never_overwritten() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    std::fs::write(dir.join("memo.txt"), "mine").unwrap();
    let mut docs = vec![untitled(&shared, 1, "memo"), untitled(&shared, 2, "memo")];
    plugin.on_shutdown(&mut docs);
    assert_eq!(
        std::fs::read_to_string(dir.join("memo.txt")).unwrap(),
        "mine"
    );
    assert!(dir.join("memo (2).txt").exists());
    assert!(dir.join("memo (3).txt").exists());
}

#[test]
fn a_name_windows_reserves_gets_a_mark() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    let mut docs = vec![untitled(&shared, 1, "con")];
    plugin.on_shutdown(&mut docs);
    assert!(dir.join("con_.txt").exists());
}

#[test]
fn closing_an_untitled_tab_without_saving_removes_its_file() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    let mut docs = vec![untitled(&shared, 1, "scratch")];
    plugin.on_shutdown(&mut docs);
    assert!(dir.join("scratch.txt").exists());
    let mut none: Vec<Box<dyn DocumentView>> = Vec::new();
    plugin.on_documents(&mut none, &mut Actions::default());
    assert!(!dir.join("scratch.txt").exists());
    assert!(WorkspaceFile::load(&rews(&dir)).unwrap().tabs.is_empty());
}

#[test]
fn a_file_changed_from_outside_is_left_alone() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    let mut docs = vec![untitled(&shared, 1, "scratch")];
    plugin.on_shutdown(&mut docs);
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(dir.join("scratch.txt"), "edited elsewhere, longer").unwrap();
    let mut none: Vec<Box<dyn DocumentView>> = Vec::new();
    plugin.on_documents(&mut none, &mut Actions::default());
    assert!(dir.join("scratch.txt").exists());
}

#[test]
fn saving_an_untitled_tab_elsewhere_moves_it_out_of_the_folder() {
    let (tmp, dir, shared, mut plugin) = workspace();
    let mut docs = vec![untitled(&shared, 1, "report")];
    plugin.on_shutdown(&mut docs);
    let saved = tmp.path().join("report-final.txt");
    docs[0].save(Some(&saved)).unwrap();
    plugin.on_documents(&mut docs, &mut Actions::default());
    assert!(!dir.join("report.txt").exists());
    assert_eq!(
        WorkspaceFile::load(&rews(&dir)).unwrap().tabs,
        vec![Tab::File(saved)]
    );
}

#[test]
fn saving_onto_its_own_file_in_the_folder_keeps_it() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    let mut docs = vec![untitled(&shared, 1, "report")];
    plugin.on_shutdown(&mut docs);
    let own = dir.join("report.txt");
    docs[0].save(Some(&own)).unwrap();
    plugin.on_documents(&mut docs, &mut Actions::default());
    assert_eq!(std::fs::read_to_string(&own).unwrap(), "report");
}

#[test]
fn opening_a_workspace_brings_back_every_tab() {
    let (tmp, dir, shared, mut plugin) = workspace();
    let named = tmp.path().join("named.txt");
    std::fs::write(&named, "on disk").unwrap();
    let mut docs = vec![untitled(&shared, 1, "kept note\nline 2")];
    plugin.on_shutdown(&mut docs);
    // The named file is a tab too: it goes into the list after the note.
    let loaded = plugin_edit::document::load_file(&named).unwrap();
    docs.push(Box::new(TextDocument::from_loaded(loaded, shared.clone())));
    plugin.on_shutdown(&mut docs);

    let mut fresh = WorkspacePlugin::new(EditShared::new());
    let mut actions = Actions::default();
    fresh.open(&rews(&dir), &mut actions);
    let mut titles = Vec::new();
    let mut paths = Vec::new();
    for action in actions.drain_actions_for_test() {
        match action {
            Action::AddDocument(mut doc) => {
                titles.push(doc.title());
                assert_eq!(
                    text_of(&mut doc).view().document().to_string(),
                    "kept note\nline 2"
                );
                assert!(doc.path().is_none());
            }
            Action::OpenPath(path) => paths.push(path),
            _ => {}
        }
    }
    assert_eq!(titles, ["kept note"]);
    assert_eq!(paths, [named]);
}

#[test]
fn the_last_workspace_is_still_open_at_the_next_start() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    let mut docs = vec![untitled(&shared, 1, "carry on")];
    plugin.on_shutdown(&mut docs);
    let state = plugin.save_state().unwrap();

    let shared = EditShared::new();
    let mut next = WorkspacePlugin::new(shared.clone());
    next.load_state(&state);
    let mut actions = Actions::default();
    next.on_enable(&mut Cx::new(&mut actions, None));
    assert_eq!(next.active(), Some(rews(&dir).as_path()));
    let added: Vec<_> = actions
        .drain_actions_for_test()
        .into_iter()
        .filter(|a| matches!(a, Action::AddDocument(_)))
        .collect();
    assert_eq!(added.len(), 1);
    // Held by the workspace from the start, so Recovery never copies it.
    assert_eq!(shared.borrow().workspace_held.len(), 1);
}

#[test]
fn closing_the_workspace_leaves_its_files() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    let mut docs = vec![untitled(&shared, 1, "stay")];
    plugin.on_shutdown(&mut docs);
    plugin.close(&mut Actions::default());
    assert!(plugin.active().is_none());
    assert!(shared.borrow().workspace_held.is_empty());
    plugin.on_documents(&mut docs, &mut Actions::default());
    assert!(dir.join("stay.txt").exists());
}

#[test]
fn a_folder_that_is_already_a_workspace_opens_instead_of_starting_over() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    let mut docs = vec![untitled(&shared, 1, "older")];
    plugin.on_shutdown(&mut docs);
    let mut again = WorkspacePlugin::new(EditShared::new());
    let mut actions = Actions::default();
    again.create_in(&dir, &mut actions);
    assert_eq!(
        WorkspaceFile::load(&rews(&dir)).unwrap().tabs,
        vec![Tab::Untitled("older.txt".to_string())]
    );
    assert!(
        actions
            .drain_actions_for_test()
            .iter()
            .any(|a| matches!(a, Action::AddDocument(_)))
    );
}

#[test]
fn recovery_leaves_what_the_workspace_keeps() {
    let tmp = tempfile::tempdir().unwrap();
    let (_ws_tmp, _dir, shared, mut plugin) = workspace();
    let mut recovery = RecoveryPlugin::new(tmp.path().join("recovery"), shared.clone());
    let mut docs = vec![untitled(&shared, 1, "only once")];
    plugin.on_documents(&mut docs, &mut Actions::default());
    assert!(plugin.keeps_on_exit(docs[0].as_mut()));
    assert!(!recovery.keeps_on_exit(docs[0].as_mut()));
    plugin.on_shutdown(&mut docs);
    recovery.on_shutdown(&mut docs);
    let copies = std::fs::read_dir(tmp.path().join("recovery"))
        .map(|d| d.count())
        .unwrap_or(0);
    assert_eq!(copies, 0);
}

#[test]
fn save_goes_onto_the_file_the_tab_is_kept_in() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    let mut docs = vec![untitled(&shared, 1, "report")];
    plugin.on_shutdown(&mut docs);
    assert_eq!(
        plugin.save_path(docs[0].as_mut()),
        Some(dir.join("report.txt"))
    );
}

#[test]
fn save_right_after_the_first_line_changed_takes_the_new_name() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    let mut docs = vec![untitled(&shared, 1, "draft")];
    plugin.on_shutdown(&mut docs);
    assert!(dir.join("draft.txt").exists());
    // Saved within the pause before the next write: the kept file still
    // has the old name, but the save follows what the tab shows now.
    text_of(&mut docs[0]).replace_all_text("final plan\nbody");
    plugin.on_documents(&mut docs, &mut Actions::default());
    assert!(dir.join("draft.txt").exists(), "not written yet");
    let saved = plugin.save_path(docs[0].as_mut()).unwrap();
    assert_eq!(saved, dir.join("final plan.txt"));

    docs[0].save(Some(&saved)).unwrap();
    plugin.on_documents(&mut docs, &mut Actions::default());
    assert!(!dir.join("draft.txt").exists(), "the old kept file goes");
    assert!(saved.exists());
}

#[test]
fn save_keeps_a_numbered_name_while_the_title_is_unchanged() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    std::fs::write(dir.join("report.txt"), "someone else's").unwrap();
    let mut docs = vec![untitled(&shared, 1, "report")];
    plugin.on_shutdown(&mut docs);
    assert_eq!(
        plugin.save_path(docs[0].as_mut()),
        Some(dir.join("report (2).txt"))
    );
}

#[test]
fn save_before_the_first_write_takes_the_name_that_write_would() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    std::fs::write(dir.join("report.txt"), "someone else's").unwrap();
    let mut doc = untitled(&shared, 1, "report");
    assert_eq!(
        plugin.save_path(doc.as_mut()),
        Some(dir.join("report (2).txt"))
    );
}

#[test]
fn save_asks_where_when_the_kept_file_was_changed_from_outside() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    let mut docs = vec![untitled(&shared, 1, "report")];
    plugin.on_shutdown(&mut docs);
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(dir.join("report.txt"), "changed elsewhere").unwrap();
    assert_eq!(plugin.save_path(docs[0].as_mut()), None);
}

#[test]
fn save_asks_where_for_an_empty_tab_or_without_a_workspace() {
    let (_tmp, _dir, shared, mut plugin) = workspace();
    let mut empty = untitled(&shared, 1, "");
    assert_eq!(plugin.save_path(empty.as_mut()), None);
    let mut none = WorkspacePlugin::new(shared.clone());
    let mut doc = untitled(&shared, 2, "report");
    assert_eq!(none.save_path(doc.as_mut()), None);
}

/// Renames `from` to `to` on disk and tells the workspace, as the tree does.
fn rename_in_tree(plugin: &mut WorkspacePlugin, from: &Path, to: &Path) {
    std::fs::rename(from, to).unwrap();
    plugin.file_renamed(from, to);
}

#[test]
fn renaming_a_kept_file_gives_its_tab_that_name() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    let mut docs = vec![untitled(&shared, 1, "draft")];
    plugin.on_shutdown(&mut docs);
    let (old, new) = (dir.join("draft.txt"), dir.join("memo.txt"));
    rename_in_tree(&mut plugin, &old, &new);
    let mut actions = Actions::default();
    plugin.on_documents(&mut docs, &mut actions);
    assert_eq!(docs[0].path(), Some(new.as_path()));
    assert_eq!(docs[0].title(), "memo.txt");
    assert!(!docs[0].is_dirty());

    // The old file does not come back with the next change.
    text_of(&mut docs[0]).replace_all_text("draft, longer");
    plugin.on_shutdown(&mut docs);
    assert!(!old.exists());
    assert_eq!(std::fs::read_to_string(&new).unwrap(), "draft");
    assert!(docs[0].is_dirty());
    let listed = WorkspaceFile::load(&rews(&dir)).unwrap();
    assert_eq!(listed.tabs, vec![Tab::File(new)]);
}

#[test]
fn text_typed_just_before_the_rename_is_in_the_renamed_file() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    let mut docs = vec![untitled(&shared, 1, "draft")];
    plugin.on_shutdown(&mut docs);
    text_of(&mut docs[0]).replace_all_text("draft and more");
    let new = dir.join("memo.txt");
    rename_in_tree(&mut plugin, &dir.join("draft.txt"), &new);
    // Saving before the tab took the name goes to the renamed file too.
    assert_eq!(plugin.save_path(docs[0].as_mut()), Some(new.clone()));
    plugin.on_shutdown(&mut docs);
    assert_eq!(std::fs::read_to_string(&new).unwrap(), "draft and more");
    assert!(!dir.join("draft.txt").exists());
}

#[test]
fn renaming_a_kept_file_changed_from_outside_leaves_the_tab_untitled() {
    let (_tmp, dir, shared, mut plugin) = workspace();
    let mut docs = vec![untitled(&shared, 1, "draft")];
    plugin.on_shutdown(&mut docs);
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(dir.join("draft.txt"), "someone else's").unwrap();
    let new = dir.join("memo.txt");
    rename_in_tree(&mut plugin, &dir.join("draft.txt"), &new);
    plugin.on_shutdown(&mut docs);
    assert!(docs[0].path().is_none());
    assert_eq!(std::fs::read_to_string(&new).unwrap(), "someone else's");
}
