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
//! starts as "New folder" with its name ready to type over. Find in folder…
//! (folders, and below the rows for the workspace folder) opens Find in
//! files there. Tabs showing a renamed file follow it; tabs showing a
//! deleted one close, unless they have unsaved changes.
//!
//! A file or folder dragged onto a folder moves into it; dropped on a file,
//! it moves into that file's folder, and below the rows, into the workspace
//! folder (as in VS Code). The folder it would land in lights up with what
//! it holds; a closed folder opens when held over for a moment, and the tree
//! scrolls when the pointer nears its top or bottom. Escape gives up. Tabs
//! showing a moved file follow it, as with a rename.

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
/// A closed folder held over this long while dragging opens.
const SPRING_OPEN: Duration = Duration::from_millis(700);
/// While dragging, the tree scrolls when the pointer is this close to its
/// top or bottom edge, in points.
const EDGE: f32 = 24.0;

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
    /// Search the files of this folder (Find in files).
    FindIn(PathBuf),
    /// Something could not be done: say so.
    Failed(String),
}

/// The drag-and-drop payload: a file or folder of the tree being dragged.
#[derive(Clone, Debug)]
struct Dragged(Entry);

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
    /// While dragging: the closed folder held over, and since when.
    spring: Option<(PathBuf, Instant)>,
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
            spring: None,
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
            self.follow_expanded(from, &to);
            self.refresh();
        }
        Ok(to)
    }

    /// Move `from` into the folder `folder`, keeping its name; an open
    /// folder stays open. `folder` opens and the moved row comes into view.
    /// `None` when it is in that folder already.
    pub fn move_into(&mut self, from: &Path, folder: &Path) -> Result<Option<PathBuf>, String> {
        let Some(to) = move_entry(from, folder)? else {
            return Ok(None);
        };
        self.follow_expanded(from, &to);
        if folder != self.root {
            self.expanded.insert(folder.to_path_buf());
        }
        self.refresh();
        self.reveal(&to);
        Ok(Some(to))
    }

    /// Folders open under `from` stay open under `to`.
    fn follow_expanded(&mut self, from: &Path, to: &Path) {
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
                to.to_path_buf()
            } else {
                to.join(rest)
            });
        }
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
    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub fn show(&mut self, ui: &mut egui::Ui, active: Option<&Path>) -> Option<Click> {
        let p = Palette::for_ui(ui);
        let font = egui::TextStyle::Body.resolve(ui.style());
        let row_height = ui.spacing().interact_size.y;
        let mut click = None;
        let mut toggle = None;
        let mut new_folder_in: Option<PathBuf> = None;
        let dragged = egui::DragAndDrop::payload::<Dragged>(ui.ctx()).map(|d| d.0.clone());
        // The folder a drop would land in, and the row held over.
        let mut held_over: Option<(PathBuf, Row)> = None;
        let mut dropped: Option<(Entry, PathBuf)> = None;
        let mut row_rects: Vec<(PathBuf, egui::Rect)> = Vec::new();
        // Under the rows, so the light of a drop target does not cover them.
        let backdrop = ui.painter().add(egui::Shape::Noop);
        let rows = self.rows();
        if rows.is_empty() {
            ui.label(egui::RichText::new("This folder is empty").color(p.ink_dim));
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        for row in rows {
            let width = ui.available_width();
            let editing = self
                .renaming
                .as_ref()
                .is_some_and(|r| r.path == row.entry.path);
            let sense = if editing {
                egui::Sense::click()
            } else {
                egui::Sense::click_and_drag()
            };
            let (rect, response) = ui.allocate_exact_size(egui::vec2(width, row_height), sense);
            row_rects.push((row.entry.path.clone(), rect));
            if !editing {
                response.dnd_set_drag_payload(Dragged(row.entry.clone()));
            }
            // Onto a folder: into it. Onto a file: beside it.
            let target = if row.entry.is_dir {
                Some(row.entry.path.clone())
            } else {
                row.entry.path.parent().map(Path::to_path_buf)
            };
            if let Some(target) = target {
                if response.dnd_hover_payload::<Dragged>().is_some() {
                    held_over = Some((target.clone(), row.clone()));
                }
                if let Some(d) = response.dnd_release_payload::<Dragged>() {
                    dropped = Some((d.0.clone(), target));
                }
            }
            let is_active = active == Some(row.entry.path.as_path());
            let is_dragged = dragged.as_ref().is_some_and(|d| d.path == row.entry.path);
            if is_dragged {
                ui.painter()
                    .rect_filled(rect, 3.0, ui.visuals().widgets.hovered.weak_bg_fill);
            } else if is_active {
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
                if row.entry.is_dir && ui.button("Find in folder…").clicked() {
                    click = Some(Click::FindIn(row.entry.path.clone()));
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
        let (below_rect, below) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), rest), egui::Sense::click());
        if below.dnd_hover_payload::<Dragged>().is_some() {
            held_over = None;
        }
        if let Some(d) = below.dnd_release_payload::<Dragged>() {
            dropped = Some((d.0.clone(), self.root.clone()));
        }
        if let Some(entry) = &dragged {
            let target = if below.contains_pointer() {
                Some(self.root.clone())
            } else {
                held_over.as_ref().map(|(t, _)| t.clone())
            };
            self.show_drag(
                ui,
                entry,
                target.clone(),
                held_over.map(|(_, r)| r),
                &row_rects,
                below_rect,
            );
            let painter = ui.painter();
            if let Some(target) = target.filter(|t| can_move_into(&entry.path, t)) {
                // The folder and what it holds, or the whole tree.
                let lit = if target == self.root {
                    row_rects
                        .iter()
                        .fold(below_rect, |all, (_, r)| all.union(*r))
                } else {
                    row_rects
                        .iter()
                        .filter(|(path, _)| path.starts_with(&target))
                        .fold(egui::Rect::NOTHING, |all, (_, r)| all.union(*r))
                };
                if lit.is_positive() {
                    painter.set(
                        backdrop,
                        egui::Shape::rect_filled(lit, 3.0, p.accent.gamma_multiply(0.14)),
                    );
                    painter.rect_stroke(
                        lit,
                        3.0,
                        egui::Stroke::new(1.0_f32, p.accent.gamma_multiply(0.6)),
                        egui::StrokeKind::Inside,
                    );
                }
            }
        } else {
            self.spring = None;
        }
        below.context_menu(|ui| {
            if ui.button("New folder").clicked() {
                new_folder_in = Some(self.root.clone());
                ui.close_menu();
            }
            if ui.button("Find in folder…").clicked() {
                click = Some(Click::FindIn(self.root.clone()));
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
        if let Some((entry, folder)) = dropped {
            self.spring = None;
            if can_move_into(&entry.path, &folder) {
                match self.move_into(&entry.path, &folder) {
                    Ok(Some(to)) => {
                        click = Some(Click::Renamed {
                            from: entry.path,
                            to,
                        });
                    }
                    Ok(None) => {}
                    Err(e) => click = Some(Click::Failed(e)),
                }
            }
        }
        click
    }

    /// While `entry` is dragged: its name follows the pointer, a closed
    /// folder held over opens after a moment, and the tree scrolls near its
    /// edges. `target` is the folder a drop would land in.
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    fn show_drag(
        &mut self,
        ui: &mut egui::Ui,
        entry: &Entry,
        target: Option<PathBuf>,
        over: Option<Row>,
        row_rects: &[(PathBuf, egui::Rect)],
        below: egui::Rect,
    ) {
        let ctx = ui.ctx().clone();
        let allowed = target
            .as_deref()
            .is_some_and(|t| can_move_into(&entry.path, t));
        if target.is_some() && !allowed && target.as_deref() != entry.path.parent() {
            // Into itself, or a folder of its own.
            ctx.set_cursor_icon(egui::CursorIcon::NoDrop);
        }
        // Spring a closed folder open.
        let closed = over
            .filter(|r| r.entry.is_dir && !r.expanded && can_move_into(&entry.path, &r.entry.path))
            .map(|r| r.entry.path);
        let held_since = self
            .spring
            .as_ref()
            .filter(|(held, _)| closed.as_ref() == Some(held))
            .map(|(_, since)| *since);
        match (closed, held_since) {
            (Some(dir), Some(since)) => {
                let waited = since.elapsed();
                if waited >= SPRING_OPEN {
                    self.spring = None;
                    self.toggle(&dir);
                } else {
                    ctx.request_repaint_after(SPRING_OPEN - waited);
                }
            }
            (Some(dir), _) => {
                self.spring = Some((dir, Instant::now()));
                ctx.request_repaint_after(SPRING_OPEN);
            }
            (None, _) => self.spring = None,
        }
        let Some(pointer) = ctx.pointer_latest_pos() else {
            return;
        };
        // Scroll near the edges, faster the closer.
        let view = ui.clip_rect();
        let tree_top = row_rects.first().map_or(below.top(), |(_, r)| r.top());
        if view.x_range().contains(pointer.x) {
            let speed = if pointer.y < view.top() + EDGE && tree_top < view.top() {
                (view.top() + EDGE - pointer.y).min(EDGE * 2.0) / 2.0
            } else if pointer.y > view.bottom() - EDGE && below.top() > view.bottom() {
                -(pointer.y - (view.bottom() - EDGE)).min(EDGE * 2.0) / 2.0
            } else {
                0.0
            };
            if speed != 0.0 {
                ui.scroll_with_delta(egui::vec2(0.0, speed));
                ctx.request_repaint();
            }
        }
        // The name under the pointer.
        let icon = if entry.is_dir {
            icons::FOLDER
        } else {
            icons::FILE
        };
        egui::Area::new(egui::Id::new("explorer_drag"))
            .order(egui::Order::Tooltip)
            .fixed_pos(pointer + egui::vec2(14.0, 6.0))
            .interactable(false)
            .show(&ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.label(format!("{icon}  {}", entry.name));
                });
            });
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

/// Whether `from` may move into the folder `folder`: not into the folder it
/// is in already, nor into itself or a folder inside it.
pub fn can_move_into(from: &Path, folder: &Path) -> bool {
    from.parent() != Some(folder) && !folder.starts_with(from)
}

/// Move `from` into the folder `folder`, keeping its name. Returns the new
/// path, or `None` when it is in that folder already.
pub fn move_entry(from: &Path, folder: &Path) -> Result<Option<PathBuf>, String> {
    if from.parent() == Some(folder) {
        return Ok(None);
    }
    let Some(name) = from.file_name() else {
        return Err("This cannot be moved.".to_string());
    };
    if folder.starts_with(from) {
        return Err(format!(
            "“{}” cannot move into itself.",
            name.to_string_lossy()
        ));
    }
    let to = folder.join(name);
    if to.exists() {
        let into = folder
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| folder.to_string_lossy().to_string());
        return Err(format!(
            "“{}” already exists in “{into}”.",
            name.to_string_lossy()
        ));
    }
    std::fs::rename(from, &to).map_err(|e| format!("Could not move: {e}"))?;
    Ok(Some(to))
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
    fn frame(ctx: &egui::Context, tree: &mut FileTree, events: Vec<egui::Event>) -> Option<Click> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(300.0, 400.0),
            )),
            events,
            ..Default::default()
        };
        let mut click = None;
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| click = tree.show(ui, None));
        });
        click
    }

    /// Drags with the mouse from `from` to `to`, a few frames on the way,
    /// and gives back what the tree said on the way and at the drop.
    fn drag(
        ctx: &egui::Context,
        tree: &mut FileTree,
        from: egui::Pos2,
        to: egui::Pos2,
    ) -> Vec<Click> {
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
        let h = ctx.style().spacing.interact_size.y;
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
}
