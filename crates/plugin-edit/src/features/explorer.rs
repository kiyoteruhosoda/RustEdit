//! The workspace folder as a tree, for the sidebar (VS Code's Explorer).
//!
//! Folders open and close with a click. A click on a file opens it in the
//! preview tab, which the next click on another file takes over while it
//! has no changes; a double click, or editing the file, keeps the tab.
//!
//! Folders are read when opened and read again every few seconds while
//! they show, so files made or removed outside the app turn up by
//! themselves.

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
}

impl FileTree {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            hidden: HashSet::new(),
            expanded: HashSet::new(),
            listings: HashMap::new(),
            reveal: None,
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
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &row.entry.name)
            });
            if self.reveal.as_deref() == Some(row.entry.path.as_path()) {
                response.scroll_to_me(None);
            }
            let response = response.on_hover_text(row.entry.path.to_string_lossy());
            if row.entry.is_dir {
                if response.clicked() {
                    toggle = Some(row.entry.path);
                }
            } else if response.double_clicked() {
                click = Some(Click::Open(row.entry.path));
            } else if response.clicked() {
                click = Some(Click::Preview(row.entry.path));
            }
        }
        // Not in the tree (a file just removed, say): stop looking for it.
        self.reveal = None;
        if let Some(dir) = toggle {
            self.toggle(&dir);
        }
        click
    }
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
}
