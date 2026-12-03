//! The workspace folder as a tree, for the sidebar (VS Code's Explorer).
//!
//! Folders open and close with a click (a double click opens one, as in
//! Windows Explorer, instead of opening and closing it again), or from the
//! right-click menu. A click on a file opens it in the
//! preview tab, which the next click on another file takes over while it
//! has no changes; a double click, or editing the file, keeps the tab.
//!
//! Folders are read when opened and read again every few seconds while
//! they show, so files made or removed outside the app turn up by
//! themselves.
//!
//! A right click offers: open in a new window (files), open or close
//! (folders), a new folder (inside a folder; beside a file; in the workspace
//! folder below the rows), rename in place (Enter keeps, Escape gives up)
//! and delete, after asking (to the Recycle Bin on Windows). A new folder
//! starts as "New folder" with its name ready to type over. Tabs showing a renamed file follow it; tabs showing a
//! deleted one close, unless they have unsaved changes.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use desk_ui::icons;
use desk_ui::theme::{self, Palette};

/// A folder showing is read again after this long.
const REREAD: Duration = Duration::from_secs(2);
/// Names never listed: they belong to tools, not to the work.
const HIDDEN_NAMES: [&str; 1] = [".git"];
/// Indent of each level, in points.
const INDENT: f32 = 12.0;
/// The name a new folder starts with.
const NEW_FOLDER: &str = "New folder";

/// One file or folder in a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
}

/// One line of the tree as it shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// 0 for what sits right in the workspace folder.
    pub depth: usize,
    pub entry: Entry,
    /// For a folder: its contents show below it.
    pub expanded: bool,
}

/// What a click on the tree asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Click {
    /// Into the preview tab.
    Preview(PathBuf),
    /// Into a tab of its own.
    Open(PathBuf),
    /// Into a window of its own.
    OpenInNewWindow(PathBuf),
    /// Renamed on disk.
    Renamed { from: PathBuf, to: PathBuf },
    /// Deleted from disk.
    Deleted(PathBuf),
    /// Something could not be done: say so.
    Failed(String),
}

/// A name being typed in place of a row's.
struct Renaming {
    path: PathBuf,
    text: String,
    /// The edit box has not shown yet: it takes the focus and selects the
    /// name without its extension when it does.
    fresh: bool,
}

struct Listing {
    read_at: Instant,
    entries: Vec<Entry>,
}

pub struct FileTree {
    root: PathBuf,
    /// Files left out of the listing, such as the workspace's own file.
    hidden: HashSet<PathBuf>,
    expanded: HashSet<PathBuf>,
    listings: HashMap<PathBuf, Listing>,
    /// Scroll this row into view when it next shows.
    reveal: Option<PathBuf>,
    renaming: Option<Renaming>,
    /// Asking whether to delete this.
    confirm_delete: Option<Entry>,
}

impl FileTree {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            hidden: HashSet::new(),
            expanded: HashSet::new(),
            listings: HashMap::new(),
            reveal: None,
            renaming: None,
            confirm_delete: None,
        }
    }

    /// Leave `path` out of the tree.
    pub fn hide(&mut self, path: impl Into<PathBuf>) {
        self.hidden.insert(path.into());
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn is_expanded(&self, dir: &Path) -> bool {
        self.expanded.contains(dir)
    }

    /// Open a closed folder, close an open one.
    pub fn toggle(&mut self, dir: &Path) {
        if !self.expanded.remove(dir) {
            self.expanded.insert(dir.to_path_buf());
            // Read it now: it may have changed while closed.
            self.listings.remove(dir);
        }
    }

    pub fn collapse_all(&mut self) {
        self.expanded.clear();
    }

    /// Make a folder in `parent` (the workspace folder, or one in it), named
    /// "New folder" or, when taken, "New folder 2" and so on. It shows with
    /// its name ready to type over.
    pub fn new_folder(&mut self, parent: &Path) -> Result<PathBuf, String> {
        let dir = make_new_folder(parent)?;
        if parent != self.root {
            self.expanded.insert(parent.to_path_buf());
        }
        self.refresh();
        self.reveal(&dir);
        self.start_rename(&dir);
        Ok(dir)
    }

    /// Start typing a new name for `path` in its row.
    pub fn start_rename(&mut self, path: &Path) {
        let text = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        self.renaming = Some(Renaming {
            path: path.to_path_buf(),
            text,
            fresh: true,
        });
    }

    /// Ask whether to delete `entry`.
    pub fn ask_delete(&mut self, entry: Entry) {
        self.confirm_delete = Some(entry);
    }

    /// What is waiting to be deleted, if the question is showing.
    pub fn asking_to_delete(&self) -> Option<&Path> {
        self.confirm_delete.as_ref().map(|e| e.path.as_path())
    }

    /// Rename `from` to `name` in the same folder, keeping the tree as it
    /// was: an open folder stays open under its new name.
    pub fn rename(&mut self, from: &Path, name: &str) -> Result<PathBuf, String> {
        let to = rename_entry(from, name)?;
        if to != from {
            let moved: Vec<PathBuf> = self
                .expanded
                .iter()
                .filter(|p| p.starts_with(from))
                .cloned()
                .collect();
            for old in moved {
                self.expanded.remove(&old);
                let rest = old.strip_prefix(from).unwrap_or(Path::new(""));
                self.expanded.insert(if rest.as_os_str().is_empty() {
                    to.clone()
                } else {
                    to.join(rest)
                });
            }
            self.refresh();
        }
        Ok(to)
    }

    /// Delete `path`, a file or a whole folder.
    pub fn delete(&mut self, path: &Path) -> Result<(), String> {
        delete_entry(path)?;
        self.expanded.retain(|p| !p.starts_with(path));
        self.refresh();
        Ok(())
    }

    /// Read every folder again on the next frame.
    pub fn refresh(&mut self) {
        self.listings.clear();
    }

    /// Open the folders above `path` and scroll it into view, when it is in
    /// the workspace. Returns whether it is.
    pub fn reveal(&mut self, path: &Path) -> bool {
        let Ok(inside) = path.strip_prefix(&self.root) else {
            return false;
        };
        if inside.as_os_str().is_empty() {
            return false;
        }
        let mut dir = self.root.clone();
        let parts: Vec<_> = inside.components().collect();
        for part in &parts[..parts.len() - 1] {
            dir.push(part);
            self.expanded.insert(dir.clone());
        }
        self.reveal = Some(path.to_path_buf());
        true
    }

    /// The lines showing, top to bottom.
    pub fn rows(&mut self) -> Vec<Row> {
        let mut rows = Vec::new();
        let root = self.root.clone();
        self.push_rows(&root, 0, &mut rows);
        rows
    }

    fn push_rows(&mut self, dir: &Path, depth: usize, rows: &mut Vec<Row>) {
        for entry in self.entries(dir) {
            let expanded = entry.is_dir && self.expanded.contains(&entry.path);
            let path = entry.path.clone();
            rows.push(Row {
                depth,
                entry,
                expanded,
            });
            if expanded {
                self.push_rows(&path, depth + 1, rows);
            }
        }
    }

    /// What `dir` holds: folders first, then files, each by name.
    fn entries(&mut self, dir: &Path) -> Vec<Entry> {
        let fresh = self
            .listings
            .get(dir)
            .is_some_and(|l| l.read_at.elapsed() < REREAD);
        if !fresh {
            let entries = read_folder(dir, &self.hidden);
            self.listings.insert(
                dir.to_path_buf(),
                Listing {
                    read_at: Instant::now(),
                    entries,
                },
            );
        }
        self.listings[dir].entries.clone()
    }

    /// Draw the tree. `active` is the file of the tab in front, marked in
    /// the tree.
    pub fn show(&mut self, ui: &mut egui::Ui, active: Option<&Path>) -> Option<Click> {
        let p = Palette::for_ui(ui);
        let font = egui::TextStyle::Body.resolve(ui.style());
        let row_height = ui.spacing().interact_size.y;
        let mut click = None;
        let mut toggle = None;
        let mut new_folder_in: Option<PathBuf> = None;
        let rows = self.rows();
        if rows.is_empty() {
            ui.label(egui::RichText::new("This folder is empty").color(p.ink_dim));
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        for row in rows {
            let width = ui.available_width();
            let (rect, response) =
                ui.allocate_exact_size(egui::vec2(width, row_height), egui::Sense::click());
            let is_active = active == Some(row.entry.path.as_path());
            if is_active {
                ui.painter()
                    .rect_filled(rect, 3.0, p.accent.gamma_multiply(0.22));
            } else if response.hovered() {
                ui.painter()
                    .rect_filled(rect, 3.0, ui.visuals().widgets.hovered.weak_bg_fill);
            }
            let mut x = rect.left() + 4.0 + row.depth as f32 * INDENT;
            let mid = rect.center().y;
            let paint = |text: &str, color: egui::Color32, x: f32| {
                ui.painter().text(
                    egui::pos2(x, mid),
                    egui::Align2::LEFT_CENTER,
                    text,
                    font.clone(),
                    color,
                );
            };
            let caret = match (row.entry.is_dir, row.expanded) {
                (true, true) => icons::CARET_DOWN,
                (true, false) => icons::CARET_RIGHT,
                (false, _) => "",
            };
            paint(caret, p.ink_dim, x);
            x += 14.0;
            let icon = match (row.entry.is_dir, row.expanded) {
                (true, true) => icons::FOLDER_OPEN,
                (true, false) => icons::FOLDER,
                (false, _) => icons::FILE,
            };
            paint(icon, p.ink_dim, x);
            x += 18.0;
            let ink = p.ink;
            let room = (rect.right() - x - 4.0).max(0.0);
            let editing = self
                .renaming
                .as_ref()
                .is_some_and(|r| r.path == row.entry.path);
            if editing {
                let name_rect = egui::Rect::from_min_max(
                    egui::pos2(x - 2.0, rect.top()),
                    egui::pos2(rect.right() - 2.0, rect.bottom()),
                );
                if let Some(done) = self.show_rename_box(ui, name_rect) {
                    click = done.or(click);
                }
            } else {
                let name = theme::fit_width(&row.entry.name, room, |s| {
                    ui.fonts(|f| f.layout_no_wrap(s.to_string(), font.clone(), ink).size().x)
                });
                ui.painter().text(
                    egui::pos2(x, mid),
                    egui::Align2::LEFT_CENTER,
                    name,
                    font.clone(),
                    ink,
                );
            }
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &row.entry.name)
            });
            if self.reveal.as_deref() == Some(row.entry.path.as_path()) {
                response.scroll_to_me(None);
            }
            let response = response.on_hover_text(row.entry.path.to_string_lossy());
            response.context_menu(|ui| {
                if row.entry.is_dir {
                    let label = if row.expanded { "Close" } else { "Open" };
                    if ui.button(label).clicked() {
                        toggle = Some(row.entry.path.clone());
                        ui.close_menu();
                    }
                } else if ui.button("Open in new window").clicked() {
                    click = Some(Click::OpenInNewWindow(row.entry.path.clone()));
                    ui.close_menu();
                }
                if ui.button("New folder").clicked() {
                    // Inside a folder; beside a file.
                    let parent = if row.entry.is_dir {
                        Some(row.entry.path.as_path())
                    } else {
                        row.entry.path.parent()
                    };
                    new_folder_in = parent.map(Path::to_path_buf);
                    ui.close_menu();
                }
                ui.separator();
                if ui.button("Rename…").clicked() {
                    self.start_rename(&row.entry.path);
                    ui.close_menu();
                }
                if ui.button("Delete").clicked() {
                    self.ask_delete(row.entry.clone());
                    ui.close_menu();
                }
            });
            if editing {
                continue;
            }
            if row.entry.is_dir {
                // The second click of a double click would close the folder
                // the first one opened.
                if response.clicked() && !response.double_clicked() && !response.triple_clicked() {
                    toggle = Some(row.entry.path);
                }
            } else if response.double_clicked() {
                click = Some(Click::Open(row.entry.path));
            } else if response.clicked() {
                click = Some(Click::Preview(row.entry.path));
            }
        }
        // Below the rows: a right click there is about the workspace folder.
        let rest = ui.available_height().max(row_height * 2.0);
        let (_, below) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), rest), egui::Sense::click());
        below.context_menu(|ui| {
            if ui.button("New folder").clicked() {
                new_folder_in = Some(self.root.clone());
                ui.close_menu();
            }
            if ui.button("Collapse folders").clicked() {
                self.collapse_all();
                ui.close_menu();
            }
        });
        // Not in the tree (a file just removed, say): stop looking for it.
        self.reveal = None;
        // Its row went away (removed from outside, or a folder closed).
        if let Some(path) = self
            .renaming
            .as_ref()
            .filter(|r| !r.fresh)
            .map(|r| r.path.clone())
            && !self.rows().iter().any(|r| r.entry.path == path)
        {
            self.renaming = None;
        }
        if let Some(dir) = toggle {
            self.toggle(&dir);
        }
        if let Some(parent) = new_folder_in
            && let Err(e) = self.new_folder(&parent)
        {
            click = Some(Click::Failed(e));
        }
        if let Some(done) = self.show_delete_question(ui.ctx()) {
            click = Some(done);
        }
        click
    }

    /// The edit box of a row being renamed. `Some` once it is done with:
    /// holding what came of it, if anything.
    fn show_rename_box(&mut self, ui: &mut egui::Ui, rect: egui::Rect) -> Option<Option<Click>> {
        let renaming = self.renaming.as_mut()?;
        let id = egui::Id::new("explorer_rename");
        let edit = egui::TextEdit::singleline(&mut renaming.text)
            .id(id)
            .margin(egui::vec2(2.0, 0.0));
        let response = ui.put(rect, edit);
        if renaming.fresh {
            renaming.fresh = false;
            response.request_focus();
            // The name without its extension, as Explorer and VS Code do.
            let stem = match renaming.text.rfind('.') {
                Some(0) | None => renaming.text.chars().count(),
                Some(dot) => renaming.text[..dot].chars().count(),
            };
            if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), id) {
                state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(stem),
                    )));
                state.store(ui.ctx(), id);
            }
            return None;
        }
        if !response.lost_focus() {
            return None;
        }
        let renaming = self.renaming.take()?;
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            return Some(None);
        }
        let from = renaming.path;
        Some(Some(match self.rename(&from, &renaming.text) {
            Ok(to) if to == from => return Some(None),
            Ok(to) => Click::Renamed { from, to },
            Err(e) => Click::Failed(e),
        }))
    }

    fn show_delete_question(&mut self, ctx: &egui::Context) -> Option<Click> {
        let entry = self.confirm_delete.clone()?;
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::new("explorer_delete")).show(ctx, |ui| {
            ui.set_max_width(360.0);
            let what = if entry.is_dir {
                format!("Delete the folder “{}” and everything in it?", entry.name)
            } else {
                format!("Delete “{}”?", entry.name)
            };
            ui.label(egui::RichText::new(what).strong());
            ui.label(if cfg!(windows) {
                "It goes to the Recycle Bin."
            } else {
                "This cannot be undone."
            });
            ui.label("Open tabs with unsaved changes stay open.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Delete").clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    answer = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    answer = Some(false);
                }
            });
        });
        if modal.should_close() && answer.is_none() {
            answer = Some(false);
        }
        match answer? {
            true => {
                self.confirm_delete = None;
                Some(match self.delete(&entry.path) {
                    Ok(()) => Click::Deleted(entry.path),
                    Err(e) => Click::Failed(e),
                })
            }
            false => {
                self.confirm_delete = None;
                None
            }
        }
    }
}

/// Make a folder in `parent` named "New folder", or "New folder 2" and so on
/// when that is taken. Returns its path.
pub fn make_new_folder(parent: &Path) -> Result<PathBuf, String> {
    for n in 1.. {
        let name = if n == 1 {
            NEW_FOLDER.to_string()
        } else {
            format!("{NEW_FOLDER} {n}")
        };
        let dir = parent.join(name);
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Could not make a folder: {e}")),
        }
    }
    unreachable!("the names never run out")
}

/// Rename `from` to `name` in the same folder. Returns the new path, the
/// same one when the name did not change.
pub fn rename_entry(from: &Path, name: &str) -> Result<PathBuf, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("A name is needed.".to_string());
    }
    if name.contains(['/', '\\']) || name == "." || name == ".." {
        return Err(format!("“{name}” cannot be a file name."));
    }
    let Some(folder) = from.parent() else {
        return Err("This cannot be renamed.".to_string());
    };
    let to = folder.join(name);
    if to == from {
        return Ok(to);
    }
    // Only the case changing (on Windows the same file): a plain rename.
    let same = from
        .file_name()
        .is_some_and(|old| old.to_string_lossy().to_lowercase() == name.to_lowercase());
    if to.exists() && !same {
        return Err(format!("“{name}” already exists here."));
    }
    std::fs::rename(from, &to).map_err(|e| format!("Could not rename: {e}"))?;
    Ok(to)
}

/// Delete a file, or a folder with everything in it. On Windows it goes to
/// the Recycle Bin.
pub fn delete_entry(path: &Path) -> Result<(), String> {
    let result = if cfg!(windows) {
        recycle(path)
    } else if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        std::fs::remove_dir_all(path).map_err(|e| e.to_string())
    } else {
        std::fs::remove_file(path).map_err(|e| e.to_string())
    };
    result.map_err(|e| format!("Could not delete: {e}"))
}

#[cfg(windows)]
fn recycle(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW,
        SHFileOperationW,
    };
    use windows::core::PCWSTR;
    // The list of paths ends with two NULs.
    let mut from: Vec<u16> = path.as_os_str().encode_wide().collect();
    from.extend([0, 0]);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_NOERRORUI.0 | FOF_SILENT.0) as u16,
        ..Default::default()
    };
    // SAFETY: `op` and the path it points to live until the call returns.
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 {
        return Err(format!("error {code:#x}"));
    }
    if op.fAnyOperationsAborted.as_bool() {
        return Err("cancelled".to_string());
    }
    Ok(())
}

#[cfg(not(windows))]
fn recycle(_path: &Path) -> Result<(), String> {
    unreachable!("the Recycle Bin is Windows only")
}

/// The folders and files in `dir`, folders first, each sorted by name
/// regardless of case. One that cannot be read lists as empty.
pub fn read_folder(dir: &Path, hidden: &HashSet<PathBuf>) -> Vec<Entry> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<Entry> = read
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let path = e.path();
            if HIDDEN_NAMES.contains(&name.as_str()) || hidden.contains(&path) {
                return None;
            }
            // Follows links, so a link to a folder opens like one.
            let is_dir = std::fs::metadata(&path).is_ok_and(|m| m.is_dir());
            Some(Entry { name, path, is_dir })
        })
        .collect();
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let first = tree.new_folder(dir.path()).unwrap();
        assert_eq!(first, dir.path().join("New folder"));
        assert!(first.is_dir());
        let second = tree.new_folder(dir.path()).unwrap();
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
        let made = tree.new_folder(&notes).unwrap();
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
}
