use super::*;

const ROOT: egui::ViewportId = egui::ViewportId::ROOT;

fn names(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|r| format!("{}{}", "  ".repeat(r.depth), r.entry.name))
        .collect()
}

fn folder() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("notes/old")).unwrap();
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(root.join("b.txt"), "b").unwrap();
    std::fs::write(root.join("A.txt"), "a").unwrap();
    std::fs::write(root.join("notes/today.txt"), "t").unwrap();
    std::fs::write(root.join("notes/old/2025.txt"), "o").unwrap();
    std::fs::write(root.join("work.rews"), "{}").unwrap();
    dir
}

#[test]
fn folders_come_first_then_files_by_name_and_tool_folders_stay_out() {
    let dir = folder();
    let mut tree = FileTree::new(dir.path());
    tree.hide(dir.path().join("work.rews"));
    assert_eq!(names(&tree.rows()), ["notes", "A.txt", "b.txt"]);
}

#[test]
fn a_folder_opens_and_closes_with_a_toggle() {
    let dir = folder();
    let mut tree = FileTree::new(dir.path());
    let notes = dir.path().join("notes");
    tree.toggle(&notes);
    assert_eq!(
        names(&tree.rows()),
        [
            "notes",
            "  old",
            "  today.txt",
            "A.txt",
            "b.txt",
            "work.rews"
        ]
    );
    assert!(tree.rows()[0].expanded);
    tree.toggle(&notes);
    assert_eq!(
        names(&tree.rows()),
        ["notes", "A.txt", "b.txt", "work.rews"]
    );
}

#[test]
fn revealing_a_file_opens_the_folders_above_it() {
    let dir = folder();
    let mut tree = FileTree::new(dir.path());
    assert!(tree.reveal(&dir.path().join("notes/old/2025.txt")));
    assert!(tree.is_expanded(&dir.path().join("notes")));
    assert!(tree.is_expanded(&dir.path().join("notes/old")));
    assert!(names(&tree.rows()).contains(&"    2025.txt".to_string()));
    // Outside the workspace: nothing changes.
    assert!(!tree.reveal(Path::new("/elsewhere/x.txt")));
}

#[test]
fn an_opened_folder_shows_files_made_while_it_was_closed() {
    let dir = folder();
    let mut tree = FileTree::new(dir.path());
    let notes = dir.path().join("notes");
    tree.toggle(&notes);
    let _ = tree.rows();
    tree.toggle(&notes);
    std::fs::write(notes.join("new.txt"), "n").unwrap();
    tree.toggle(&notes);
    assert!(names(&tree.rows()).contains(&"  new.txt".to_string()));
}

#[test]
fn refresh_reads_the_folders_again() {
    let dir = folder();
    let mut tree = FileTree::new(dir.path());
    let _ = tree.rows();
    std::fs::write(dir.path().join("c.txt"), "c").unwrap();
    tree.refresh();
    assert!(names(&tree.rows()).contains(&"c.txt".to_string()));
}

#[test]
fn rename_keeps_the_folder_and_an_open_folder_stays_open() {
    let dir = folder();
    let mut tree = FileTree::new(dir.path());
    let notes = dir.path().join("notes");
    tree.toggle(&notes);
    tree.toggle(&notes.join("old"));
    let to = tree.rename(&notes, "memo").unwrap();
    assert_eq!(to, dir.path().join("memo"));
    assert!(tree.is_expanded(&to));
    assert!(tree.is_expanded(&to.join("old")));
    assert!(names(&tree.rows()).contains(&"    2025.txt".to_string()));
}

#[test]
fn rename_refuses_a_name_taken_or_unusable() {
    let dir = folder();
    let a = dir.path().join("A.txt");
    assert!(
        rename_entry(&a, "b.txt")
            .unwrap_err()
            .contains("already exists")
    );
    assert!(rename_entry(&a, "  ").is_err());
    assert!(rename_entry(&a, "x/y.txt").is_err());
    assert!(rename_entry(&a, "..").is_err());
    // Unchanged: nothing to do.
    assert_eq!(rename_entry(&a, "A.txt").unwrap(), a);
    // Only the case: allowed, even where the file system ignores case.
    let lower = rename_entry(&a, "a.txt").unwrap();
    assert!(lower.exists());
    assert_eq!(std::fs::read_to_string(lower).unwrap(), "a");
}

#[test]
fn a_new_folder_takes_a_free_name_and_waits_for_its_real_one() {
    let dir = folder();
    let mut tree = FileTree::new(dir.path());
    tree.hide(dir.path().join("work.rews"));
    let first = tree.new_folder(dir.path(), ROOT).unwrap();
    assert_eq!(first, dir.path().join("New folder"));
    assert!(first.is_dir());
    let second = tree.new_folder(dir.path(), ROOT).unwrap();
    assert_eq!(second, dir.path().join("New folder 2"));
    assert_eq!(
        names(&tree.rows()),
        ["New folder", "New folder 2", "notes", "A.txt", "b.txt"]
    );
    // Its name is ready to type over.
    assert_eq!(tree.renaming.as_ref().map(|r| r.path.clone()), Some(second));
}

#[test]
fn a_new_folder_inside_a_closed_folder_opens_it() {
    let dir = folder();
    let mut tree = FileTree::new(dir.path());
    let notes = dir.path().join("notes");
    let made = tree.new_folder(&notes, ROOT).unwrap();
    assert_eq!(made, notes.join("New folder"));
    assert!(tree.is_expanded(&notes));
    assert!(names(&tree.rows()).contains(&"  New folder".to_string()));
    // Renamed like any other folder.
    let to = tree.rename(&made, "drafts").unwrap();
    assert!(to.is_dir());
    assert!(!made.exists());
}

#[test]
fn delete_removes_a_file_or_a_whole_folder() {
    let dir = folder();
    let mut tree = FileTree::new(dir.path());
    let notes = dir.path().join("notes");
    tree.toggle(&notes);
    tree.delete(&dir.path().join("b.txt")).unwrap();
    tree.delete(&notes).unwrap();
    assert!(!notes.exists());
    assert!(!tree.is_expanded(&notes));
    assert_eq!(names(&tree.rows()), ["A.txt", "work.rews"]);
}

#[test]
fn a_file_moves_into_a_folder_and_an_open_folder_stays_open_when_moved() {
    let dir = folder();
    let root = dir.path();
    let mut tree = FileTree::new(root);
    tree.hide(root.join("work.rews"));
    let to = tree
        .move_into(&root.join("b.txt"), &root.join("notes"))
        .unwrap();
    assert_eq!(to, Some(root.join("notes/b.txt")));
    assert_eq!(
        std::fs::read_to_string(root.join("notes/b.txt")).unwrap(),
        "b"
    );
    assert!(!root.join("b.txt").exists());
    // The folder it went into opens, to show it.
    assert!(tree.is_expanded(&root.join("notes")));

    // A folder with an open folder inside moves out to the top.
    tree.toggle(&root.join("notes/old"));
    std::fs::create_dir(root.join("archive")).unwrap();
    tree.refresh();
    let moved = tree
        .move_into(&root.join("notes"), &root.join("archive"))
        .unwrap();
    assert_eq!(moved, Some(root.join("archive/notes")));
    assert!(tree.is_expanded(&root.join("archive/notes")));
    assert!(tree.is_expanded(&root.join("archive/notes/old")));
    assert!(root.join("archive/notes/old/2025.txt").exists());
    assert_eq!(
        names(&tree.rows()),
        [
            "archive",
            "  notes",
            "    old",
            "      2025.txt",
            "    b.txt",
            "    today.txt",
            "A.txt",
        ]
    );
}

#[test]
fn moving_refuses_itself_its_own_folders_and_a_name_taken() {
    let dir = folder();
    let root = dir.path();
    let mut tree = FileTree::new(root);
    let notes = root.join("notes");
    // Where it is already: nothing to do.
    assert_eq!(tree.move_into(&root.join("A.txt"), root).unwrap(), None);
    assert!(!can_move_into(&root.join("A.txt"), root));
    // Into itself or a folder inside it.
    assert!(!can_move_into(&notes, &notes));
    assert!(!can_move_into(&notes, &notes.join("old")));
    assert!(tree.move_into(&notes, &notes.join("old")).is_err());
    assert!(notes.join("old").is_dir());
    // A name taken there.
    std::fs::write(notes.join("A.txt"), "other").unwrap();
    let err = tree.move_into(&root.join("A.txt"), &notes).unwrap_err();
    assert!(err.contains("already exists"), "{err}");
    assert_eq!(
        std::fs::read_to_string(notes.join("A.txt")).unwrap(),
        "other"
    );
    assert_eq!(std::fs::read_to_string(root.join("A.txt")).unwrap(), "a");
    // A sibling folder whose name starts the same is not inside it.
    std::fs::create_dir(root.join("notes2")).unwrap();
    assert!(can_move_into(&notes, &root.join("notes2")));
}

/// Runs the tree in a bare window for one frame of `events`.
fn frame(ctx: &egui::Context, tree: &mut FileTree, events: Vec<egui::Event>) -> Vec<Click> {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(300.0, 400.0),
        )),
        events,
        ..Default::default()
    };
    let mut clicks = Vec::new();
    ctx.run_ui(input, |ui| {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| clicks = tree.show(ui, None));
    })
    .drop_without_applying_deltas();
    clicks
}

/// Drags with the mouse from `from` to `to`, a few frames on the way,
/// and gives back what the tree said on the way and at the drop.
fn drag(ctx: &egui::Context, tree: &mut FileTree, from: egui::Pos2, to: egui::Pos2) -> Vec<Click> {
    use egui::{Event, PointerButton};
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let mut said = Vec::new();
    said.extend(frame(ctx, tree, vec![Event::PointerMoved(from)]));
    said.extend(frame(ctx, tree, vec![button(from, true)]));
    for step in 1..=4 {
        let at = from + (to - from) * (step as f32 / 4.0);
        said.extend(frame(ctx, tree, vec![Event::PointerMoved(at)]));
    }
    said.extend(frame(ctx, tree, vec![Event::PointerMoved(to)]));
    said.extend(frame(ctx, tree, vec![button(to, false)]));
    said.extend(frame(ctx, tree, vec![]));
    said
}

/// The middle of row `i` of the tree, in a window from `frame`.
fn row_at(ctx: &egui::Context, i: usize) -> egui::Pos2 {
    let h = ctx.global_style().spacing.interact_size.y;
    egui::pos2(60.0, h * i as f32 + h / 2.0)
}

#[test]
fn dragging_a_file_onto_a_folder_moves_it_there() {
    let dir = folder();
    let root = dir.path();
    let mut tree = FileTree::new(root);
    tree.hide(root.join("work.rews"));
    let ctx = egui::Context::default();
    frame(&ctx, &mut tree, vec![]);
    assert_eq!(names(&tree.rows()), ["notes", "A.txt", "b.txt"]);
    // b.txt (row 2) onto notes (row 0).
    let said = drag(&ctx, &mut tree, row_at(&ctx, 2), row_at(&ctx, 0));
    assert_eq!(
        said,
        [Click::Renamed {
            from: root.join("b.txt"),
            to: root.join("notes/b.txt"),
        }]
    );
    assert!(root.join("notes/b.txt").exists());
    assert_eq!(
        names(&tree.rows()),
        ["notes", "  old", "  b.txt", "  today.txt", "A.txt"]
    );
}

#[test]
fn dragging_onto_a_file_or_below_the_rows_moves_into_that_folder() {
    let dir = folder();
    let root = dir.path();
    let mut tree = FileTree::new(root);
    tree.hide(root.join("work.rews"));
    tree.toggle(&root.join("notes"));
    let ctx = egui::Context::default();
    frame(&ctx, &mut tree, vec![]);
    assert_eq!(
        names(&tree.rows()),
        ["notes", "  old", "  today.txt", "A.txt", "b.txt"]
    );
    // A.txt (row 3) onto today.txt (row 2): into notes, beside it.
    let said = drag(&ctx, &mut tree, row_at(&ctx, 3), row_at(&ctx, 2));
    assert_eq!(
        said,
        [Click::Renamed {
            from: root.join("A.txt"),
            to: root.join("notes/A.txt"),
        }]
    );
    assert_eq!(
        names(&tree.rows()),
        ["notes", "  old", "  A.txt", "  today.txt", "b.txt"]
    );
    // today.txt (row 3) below the rows: back to the workspace folder.
    let said = drag(&ctx, &mut tree, row_at(&ctx, 3), row_at(&ctx, 12));
    assert_eq!(
        said,
        [Click::Renamed {
            from: root.join("notes/today.txt"),
            to: root.join("today.txt"),
        }]
    );
    assert!(root.join("today.txt").exists());
}

#[test]
fn dragging_a_folder_into_itself_or_where_it_is_does_nothing() {
    let dir = folder();
    let root = dir.path();
    let mut tree = FileTree::new(root);
    tree.hide(root.join("work.rews"));
    tree.toggle(&root.join("notes"));
    let ctx = egui::Context::default();
    frame(&ctx, &mut tree, vec![]);
    // notes (row 0) onto its own folder old (row 1).
    assert!(drag(&ctx, &mut tree, row_at(&ctx, 0), row_at(&ctx, 1)).is_empty());
    // notes onto A.txt (row 3), which is where notes is already.
    assert!(drag(&ctx, &mut tree, row_at(&ctx, 0), row_at(&ctx, 3)).is_empty());
    assert!(root.join("notes/old/2025.txt").exists());
    assert_eq!(
        names(&tree.rows()),
        ["notes", "  old", "  today.txt", "A.txt", "b.txt"]
    );
}

/// A click of the main button at `pos`, and what the tree said to it.
fn click_at(ctx: &egui::Context, tree: &mut FileTree, pos: egui::Pos2) -> Vec<Click> {
    let button = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let mut said = frame(ctx, tree, vec![egui::Event::PointerMoved(pos)]);
    said.extend(frame(ctx, tree, vec![button(true)]));
    said.extend(frame(ctx, tree, vec![button(false)]));
    said.extend(frame(ctx, tree, vec![]));
    said
}

fn typed(text: &str) -> Vec<egui::Event> {
    vec![egui::Event::Text(text.to_string())]
}

fn key(key: egui::Key) -> Vec<egui::Event> {
    vec![egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }]
}

/// The tree of `folder()` drawn once: notes, A.txt, b.txt.
fn drawn(root: &Path) -> (egui::Context, FileTree) {
    let mut tree = FileTree::new(root);
    tree.hide(root.join("work.rews"));
    let ctx = egui::Context::default();
    frame(&ctx, &mut tree, vec![]);
    (ctx, tree)
}

#[test]
fn typing_replaces_the_name_but_not_the_extension_and_enter_renames() {
    let dir = folder();
    let root = dir.path();
    let (ctx, mut tree) = drawn(root);
    tree.start_rename(&root.join("b.txt"), ROOT);
    frame(&ctx, &mut tree, vec![]);
    frame(&ctx, &mut tree, typed("memo"));
    let said = frame(&ctx, &mut tree, key(egui::Key::Enter));
    assert_eq!(
        said,
        [Click::Renamed {
            from: root.join("b.txt"),
            to: root.join("memo.txt"),
        }]
    );
    assert!(root.join("memo.txt").exists());
    assert!(!root.join("b.txt").exists());
}

#[test]
fn escape_leaves_the_name_as_it_was() {
    let dir = folder();
    let root = dir.path();
    let (ctx, mut tree) = drawn(root);
    tree.start_rename(&root.join("b.txt"), ROOT);
    frame(&ctx, &mut tree, vec![]);
    frame(&ctx, &mut tree, typed("memo"));
    assert!(frame(&ctx, &mut tree, key(egui::Key::Escape)).is_empty());
    assert!(root.join("b.txt").exists());
    assert!(tree.renaming.is_none());
}

/// Renames row `from` to `name` by clicking row `row`, and what the tree said.
fn rename_by_clicking(tree: &mut FileTree, from: &Path, name: &str, row: usize) -> Vec<Click> {
    let ctx = egui::Context::default();
    frame(&ctx, tree, vec![]);
    tree.start_rename(from, ROOT);
    frame(&ctx, tree, vec![]);
    frame(&ctx, tree, typed(name));
    click_at(&ctx, tree, row_at(&ctx, row))
}

#[test]
fn clicking_another_file_renames_and_opens_that_file() {
    // The row clicked is drawn after the name box, then before it.
    for (from, row, clicked) in [("A.txt", 2, "b.txt"), ("b.txt", 1, "A.txt")] {
        let dir = folder();
        let root = dir.path();
        let (_, mut tree) = drawn(root);
        let said = rename_by_clicking(&mut tree, &root.join(from), "memo", row);
        assert_eq!(
            said,
            [
                Click::Renamed {
                    from: root.join(from),
                    to: root.join("memo.txt"),
                },
                Click::Preview(root.join(clicked)),
            ]
        );
        assert!(root.join("memo.txt").exists());
    }
}

#[test]
fn clicking_a_file_in_the_folder_being_renamed_opens_it_from_the_new_place() {
    let dir = folder();
    let root = dir.path();
    let (_, mut tree) = drawn(root);
    let notes = root.join("notes");
    tree.toggle(&notes);
    // notes, old, today.txt
    let said = rename_by_clicking(&mut tree, &notes, "memo", 2);
    assert_eq!(
        said,
        [
            Click::Renamed {
                from: notes,
                to: root.join("memo"),
            },
            Click::Preview(root.join("memo/today.txt")),
        ]
    );
}

#[test]
fn a_name_is_only_typed_in_the_window_it_was_asked_for_in() {
    let dir = folder();
    let root = dir.path();
    let (ctx, mut tree) = drawn(root);
    let other = egui::ViewportId::from_hash_of("other window");
    tree.start_rename(&root.join("b.txt"), other);
    frame(&ctx, &mut tree, vec![]);
    // This window neither takes the keyboard nor uses up the box's first frame.
    assert_eq!(ctx.memory(|m| m.focused()), None);
    assert!(tree.renaming.as_ref().is_some_and(|r| r.fresh));

    tree.start_rename(&root.join("b.txt"), ROOT);
    frame(&ctx, &mut tree, vec![]);
    assert!(ctx.memory(|m| m.focused()).is_some());
}
