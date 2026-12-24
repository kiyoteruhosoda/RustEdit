//! Workspaces: a folder that holds the work in progress.
//!
//! A workspace is a folder with one `.rews` file in it, named after the
//! folder. While one is open:
//!
//! * every untitled tab with text in it is written into the folder as
//!   `<tab name>.txt` (the name the tab shows, made safe for a file name),
//!   shortly after it changes, and follows the tab's name when that changes;
//! * the `.rews` file lists the open tabs, so opening the workspace again
//!   brings them all back.
//!
//! The untitled tabs stay untitled: they still show as unsaved. Saving one
//! writes it into the folder under the name the tab shows at that moment,
//! without the save dialog (the file is usually already there, so the
//! dialog would only ask to overwrite it);
//! "Save As" still asks where. Files with a name are never written here: as
//! everywhere else, only an explicit save writes them.
//!
//! Renaming or moving such a file in the tree gives its tab that name: from
//! then on the tab is an ordinary file, as if saved there.
//!
//! Only files this plugin wrote are renamed or deleted, and only while they
//! are as it left them: a file changed from outside is left alone.
//!
//! The sidebar shows the folder as a tree ([`super::explorer`]): a click
//! opens a file in the preview tab, a double click in a tab of its own; a
//! right click renames, deletes or opens in a new window.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use desk_shell::{Action, Actions, CommandSpec, Cx, DocumentView, Event, Plugin, PluginInfo};
use desk_ui::icons;

use super::explorer::{Click, FileTree};
use crate::document::TextDocument;
use crate::shared::Shared;

const ID: &str = "workspace";
pub const NEW: &str = "workspace.new";
pub const OPEN: &str = "workspace.open";
pub const CLOSE: &str = "workspace.close";
/// Extension of the file that marks a folder as a workspace.
pub const EXTENSION: &str = "rews";
/// A file is written once the typing pauses for this long.
const SETTLE: Duration = Duration::from_secs(1);
/// Names Windows keeps for devices: a file cannot be called these.
const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// What the `.rews` file holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceFile {
    pub version: u32,
    pub tabs: Vec<Tab>,
}

/// One tab of a workspace, in tab order.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tab {
    /// A file with a name, anywhere.
    File(PathBuf),
    /// An untitled tab, kept in the workspace folder under this file name.
    Untitled(String),
}

impl WorkspaceFile {
    pub fn new(tabs: Vec<Tab>) -> Self {
        Self { version: 1, tabs }
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        serde_json::from_slice(&bytes).map_err(|e| format!("not a workspace file ({e})"))
    }

    fn store(&self, path: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        write_replacing(path, &bytes)
    }
}

/// An untitled tab the workspace keeps.
#[derive(Default)]
struct Bound {
    /// Its file in the folder, once written.
    name: Option<String>,
    /// Document version last written.
    version: Option<u64>,
    /// The file's modification time right after writing it: when it still
    /// has this, nobody else has touched it.
    mtime: Option<SystemTime>,
}

pub struct WorkspacePlugin {
    shared: Shared,
    /// The open workspace's `.rews` file.
    active: Option<PathBuf>,
    /// The untitled tabs of the last workspace were brought back at start.
    started: bool,
    /// By recovery id.
    bound: HashMap<String, Bound>,
    /// When each bound document was first seen changed since it was written.
    changed_at: HashMap<String, (u64, Instant)>,
    /// Bound documents whose file was renamed or moved in the tree, and where
    /// it is now: they take that name the next time the documents are at hand.
    named: HashMap<String, PathBuf>,
    /// The tab list last written to the `.rews` file.
    written_tabs: Option<Vec<Tab>>,
    /// The folder's tree in the sidebar, made when first shown.
    tree: Option<FileTree>,
}

impl WorkspacePlugin {
    pub fn new(shared: Shared) -> Self {
        Self {
            shared,
            active: None,
            started: false,
            bound: HashMap::new(),
            changed_at: HashMap::new(),
            named: HashMap::new(),
            written_tabs: None,
            tree: None,
        }
    }

    /// The tree of the open workspace's folder.
    pub fn tree(&mut self) -> Option<&mut FileTree> {
        let file = self.active.clone()?;
        let folder = file.parent()?;
        if self.tree.as_ref().is_none_or(|t| t.root() != folder) {
            let mut tree = FileTree::new(folder);
            tree.hide(&file);
            self.tree = Some(tree);
        }
        self.tree.as_mut()
    }

    /// The open workspace's `.rews` file.
    pub fn active(&self) -> Option<&Path> {
        self.active.as_deref()
    }

    fn folder(&self) -> Option<&Path> {
        self.active.as_deref().and_then(Path::parent)
    }

    fn name(&self) -> Option<String> {
        self.active
            .as_deref()
            .and_then(Path::file_stem)
            .map(|n| n.to_string_lossy().to_string())
    }

    /// Make `dir` a workspace and open it. A folder that already is one
    /// opens as it is. The tabs open now become its tabs.
    pub fn create_in(&mut self, dir: &Path, actions: &mut Actions) {
        if let Some(existing) = workspace_file_in(dir) {
            self.open(&existing, actions);
            return;
        }
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "workspace".to_string());
        let file = dir.join(format!("{name}.{EXTENSION}"));
        if let Err(e) =
            std::fs::create_dir_all(dir).and_then(|()| WorkspaceFile::new(Vec::new()).store(&file))
        {
            actions.error(format!("Could not create the workspace: {e}"));
            return;
        }
        self.close_quietly();
        self.active = Some(file);
        actions.info(format!(
            "Workspace created: {}. Untitled tabs are kept in {}",
            name,
            dir.display()
        ));
    }

    /// Open the workspace that `file` describes, bringing back its tabs.
    pub fn open(&mut self, file: &Path, actions: &mut Actions) {
        if self.active.as_deref() == Some(file) {
            actions.info(format!(
                "{} is already open",
                self.name().unwrap_or_default()
            ));
            return;
        }
        let contents = match WorkspaceFile::load(file) {
            Ok(contents) => contents,
            Err(e) => {
                actions.error(format!("Could not open the workspace: {e}"));
                return;
            }
        };
        self.close_quietly();
        self.active = Some(file.to_path_buf());
        self.written_tabs = Some(contents.tabs.clone());
        let missing = self.bring_back(&contents.tabs, true, actions);
        let name = self.name().unwrap_or_default();
        actions.info(match missing {
            0 => format!("Workspace opened: {name}"),
            n => format!("Workspace opened: {name} ({n} files could not be found)"),
        });
    }

    /// Stop keeping untitled tabs in the folder. The tabs stay open, and
    /// the files stay in the folder.
    pub fn close(&mut self, actions: &mut Actions) {
        if let Some(name) = self.name() {
            self.close_quietly();
            actions.info(format!("Workspace closed: {name}"));
        }
    }

    fn close_quietly(&mut self) {
        self.active = None;
        self.tree = None;
        self.bound.clear();
        self.changed_at.clear();
        self.named.clear();
        self.written_tabs = None;
        self.shared.borrow_mut().workspace_held.clear();
    }

    /// Reopen a workspace's tabs: untitled ones from their files in the
    /// folder, named ones too when `named` (at start, the app reopens those
    /// itself). Returns how many could not be found.
    fn bring_back(&mut self, tabs: &[Tab], named: bool, actions: &mut Actions) -> usize {
        let Some(folder) = self.folder().map(Path::to_path_buf) else {
            return 0;
        };
        let mut missing = 0;
        for tab in tabs {
            match tab {
                Tab::File(path) if named => {
                    if path.exists() {
                        actions.push(Action::OpenPath(path.clone()));
                    } else {
                        missing += 1;
                    }
                }
                Tab::File(_) => {}
                Tab::Untitled(name) => {
                    let path = folder.join(name);
                    let Ok(bytes) = std::fs::read(&path) else {
                        missing += 1;
                        continue;
                    };
                    let text = crate::encoding::decode(&bytes).text;
                    let given = Path::new(name)
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| name.clone());
                    let doc = TextDocument::from_text(&given, &text, self.shared.clone());
                    let id = doc.recovery_id().to_string();
                    self.bound.insert(
                        id.clone(),
                        Bound {
                            name: Some(name.clone()),
                            version: Some(doc.view().document().version()),
                            mtime: mtime(&path),
                        },
                    );
                    self.shared.borrow_mut().workspace_held.insert(id);
                    actions.push(Action::AddDocument(Box::new(doc)));
                }
            }
        }
        missing
    }

    /// Whether `name` in the folder is still as this plugin left it.
    fn untouched(&self, name: &str, written: Option<SystemTime>) -> bool {
        let Some(folder) = self.folder() else {
            return false;
        };
        written.is_some() && mtime(&folder.join(name)) == written
    }

    /// A file name in the folder for a tab called `wanted`: that name, or
    /// with " (2)", " (3)"… when another file has it.
    fn free_name(&self, wanted: &str, own: Option<&str>) -> String {
        let folder = self.folder().unwrap_or(Path::new("."));
        let taken: HashSet<&str> = self
            .bound
            .values()
            .filter_map(|b| b.name.as_deref())
            .filter(|n| Some(*n) != own)
            .collect();
        let path = Path::new(wanted);
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let ext = path
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default();
        (1..)
            .map(|n| match n {
                1 => wanted.to_string(),
                n => format!("{stem} ({n}){ext}"),
            })
            .find(|name| {
                Some(name.as_str()) == own
                    || (!taken.contains(name.as_str()) && !folder.join(name).exists())
            })
            .unwrap_or_else(|| wanted.to_string())
    }

    /// `from` became `to` in the tree. When it is the file an untitled tab is
    /// kept in, that tab is to take the name; otherwise the next write would
    /// make the old file again beside the renamed one.
    pub fn file_renamed(&mut self, from: &Path, to: &Path) {
        let Some(folder) = self.folder() else {
            return;
        };
        let kept = self.bound.iter().find(|(_, b)| {
            b.name.as_deref().is_some_and(|n| folder.join(n) == from)
                // Changed from outside, it is no longer the tab's text.
                && b.mtime.is_some()
                && b.mtime == mtime(to)
        });
        let id = kept.map(|(id, _)| id.clone()).or_else(|| {
            // Renamed again before the tab took the first name.
            let mut waiting = self.named.iter();
            waiting
                .find(|(_, at)| at.as_path() == from)
                .map(|(id, _)| id.clone())
        });
        if let Some(id) = id {
            self.named.insert(id, to.to_path_buf());
        }
    }

    /// Bring one untitled tab's file up to date. `now` skips the pause.
    fn keep(&mut self, doc: &mut TextDocument, now: bool, actions: &mut Actions) {
        let Some(folder) = self.folder().map(Path::to_path_buf) else {
            return;
        };
        let id = doc.recovery_id().to_string();
        let version = doc.view().document().version();
        let bound = self.bound.entry(id.clone()).or_default();
        if bound.version == Some(version) {
            return;
        }
        if !now {
            // Wait for a pause, as Recovery does: no write per keystroke.
            match self.changed_at.get(&id) {
                Some((v, at)) if *v == version => {
                    if at.elapsed() < SETTLE {
                        return;
                    }
                }
                _ => {
                    self.changed_at.insert(id, (version, Instant::now()));
                    return;
                }
            }
        }
        let text = doc.view().document().to_string();
        let (old_name, old_mtime) = {
            let b = &self.bound[&id];
            (b.name.clone(), b.mtime)
        };
        if text.is_empty() {
            // Emptied: nothing to keep, so its file goes (if still ours).
            if let Some(old) = &old_name
                && self.untouched(old, old_mtime)
            {
                let _ = std::fs::remove_file(folder.join(old));
            }
            self.bound.insert(
                id,
                Bound {
                    version: Some(version),
                    ..Bound::default()
                },
            );
            return;
        }
        let wanted = tab_file_name(doc);
        let name = if old_name.as_deref() == Some(wanted.as_str()) {
            wanted
        } else {
            let name = self.free_name(&wanted, old_name.as_deref());
            // Renamed: move the old file, so the folder holds one per tab.
            if let Some(old) = &old_name
                && self.untouched(old, old_mtime)
                && *old != name
            {
                let _ = std::fs::rename(folder.join(old), folder.join(&name));
            }
            name
        };
        let bytes = crate::encoding::encode(&text, doc.encoding())
            .unwrap_or_else(|_| text.clone().into_bytes());
        let path = folder.join(&name);
        match write_replacing(&path, &bytes) {
            Ok(()) => {
                self.bound.insert(
                    id,
                    Bound {
                        name: Some(name),
                        version: Some(version),
                        mtime: mtime(&path),
                    },
                );
            }
            Err(e) => actions.error(format!("Could not keep {name} in the workspace: {e}")),
        }
    }

    /// A tab the workspace kept is gone: closed without saving, or saved
    /// to a file of its own (`saved_to`). Its file in the folder goes,
    /// unless it is the very file it was saved to, or someone changed it.
    fn let_go(&mut self, id: &str, saved_to: Option<&Path>) {
        self.changed_at.remove(id);
        self.named.remove(id);
        self.shared.borrow_mut().workspace_held.remove(id);
        let Some(bound) = self.bound.remove(id) else {
            return;
        };
        let (Some(folder), Some(name)) = (self.folder(), bound.name.as_deref()) else {
            return;
        };
        let path = folder.join(name);
        if saved_to == Some(path.as_path()) || !self.untouched(name, bound.mtime) {
            return;
        }
        let _ = std::fs::remove_file(path);
    }

    /// Keep the files and the tab list up to date. `now` skips the pause.
    fn sync(&mut self, docs: &mut [Box<dyn DocumentView>], now: bool, actions: &mut Actions) {
        if self.active.is_none() {
            return;
        }
        let mut live: HashSet<String> = HashSet::new();
        let mut tabs: Vec<Tab> = Vec::new();
        for doc in docs.iter_mut() {
            let path = doc.path().map(Path::to_path_buf);
            let Some(text_doc) = doc.as_any_mut().downcast_mut::<TextDocument>() else {
                if let Some(path) = path {
                    tabs.push(Tab::File(path));
                }
                continue;
            };
            let id = text_doc.recovery_id().to_string();
            let path = match self.named.remove(&id) {
                Some(to) if path.is_none() => match text_doc.save(Some(&to)) {
                    Ok(()) => Some(to),
                    Err(e) => {
                        actions.error(format!("Could not save {}: {e}", to.display()));
                        None
                    }
                },
                _ => path,
            };
            if let Some(path) = path {
                if self.bound.contains_key(&id) {
                    self.let_go(&id, Some(&path));
                }
                tabs.push(Tab::File(path));
                continue;
            }
            live.insert(id.clone());
            self.shared.borrow_mut().workspace_held.insert(id.clone());
            self.keep(text_doc, now, actions);
            if let Some(name) = self.bound.get(&id).and_then(|b| b.name.clone()) {
                tabs.push(Tab::Untitled(name));
            }
        }
        let gone: Vec<String> = self
            .bound
            .keys()
            .filter(|id| !live.contains(*id))
            .cloned()
            .collect();
        for id in gone {
            self.let_go(&id, None);
        }
        if self.written_tabs.as_ref() != Some(&tabs) {
            let file = self.active.clone().unwrap_or_default();
            let contents = WorkspaceFile::new(tabs.clone());
            match contents.store(&file) {
                Ok(()) => self.written_tabs = Some(tabs),
                Err(e) => actions.error(format!("Could not update the workspace file: {e}")),
            }
        }
    }
}

/// The workspace file in `dir`, if it has one.
pub fn workspace_file_in(dir: &Path) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == EXTENSION) && p.is_file())
        .collect();
    found.sort();
    found.into_iter().next()
}

/// The file name for an untitled tab: what the tab shows, without the
/// characters a file name cannot have, plus `.txt`.
pub fn tab_file_name(doc: &TextDocument) -> String {
    let name = doc
        .suggested_file_name()
        .unwrap_or_else(|| format!("{}.txt", doc.given_title()));
    let path = Path::new(&name);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    if RESERVED.contains(&stem.to_ascii_uppercase().as_str()) {
        let ext = path
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default();
        return format!("{stem}_{ext}");
    }
    name
}

fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Write beside the target and rename over it, so a failure part-way leaves
/// the old file whole.
fn write_replacing(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(path.file_name().unwrap_or_default());
    tmp_name.push(".rustedit-tmp");
    let tmp = path.with_file_name(tmp_name);
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

impl Plugin for WorkspacePlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: ID,
            name: "Workspaces",
            description: "A folder that keeps your untitled tabs as files, and reopens all your tabs.",
            default_enabled: true,
            required: false,
        }
    }

    /// The workspace open at the last exit is still open: its untitled
    /// tabs come back (the app reopens the named ones itself).
    fn on_enable(&mut self, cx: &mut Cx<'_>) {
        if self.started {
            return;
        }
        self.started = true;
        let Some(file) = self.active.clone() else {
            return;
        };
        match WorkspaceFile::load(&file) {
            Ok(contents) => {
                self.written_tabs = Some(contents.tabs.clone());
                self.bring_back(&contents.tabs, false, cx.actions);
            }
            Err(e) => {
                self.active = None;
                cx.actions.error(format!(
                    "Could not reopen the workspace {}: {e}",
                    file.display()
                ));
            }
        }
    }

    fn on_disable(&mut self, _cx: &mut Cx<'_>) {
        self.close_quietly();
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![
            CommandSpec::new(NEW, "New workspace…")
                .menu("File")
                .icon(icons::FOLDER_PLUS),
            CommandSpec::new(OPEN, "Open workspace…")
                .menu("File")
                .icon(icons::FOLDER_OPEN),
            CommandSpec::new(CLOSE, "Close workspace")
                .menu("File")
                .icon(icons::FOLDER_MINUS),
        ]
    }

    fn can_run(&self, id: &str, _cx: &mut Cx<'_>) -> bool {
        id != CLOSE || self.active.is_some()
    }

    fn run_command(&mut self, id: &str, cx: &mut Cx<'_>) {
        match id {
            NEW => {
                if let Some(dir) = rfd::FileDialog::new()
                    .set_title("Choose a folder for the workspace")
                    .pick_folder()
                {
                    self.create_in(&dir, cx.actions);
                }
            }
            OPEN => {
                if let Some(file) = rfd::FileDialog::new()
                    .add_filter("RustEdit workspace", &[EXTENSION])
                    .pick_file()
                {
                    self.open(&file, cx.actions);
                }
            }
            CLOSE => self.close(cx.actions),
            _ => {}
        }
    }

    fn sidebar_title(&self) -> Option<String> {
        self.name()
    }

    fn show_sidebar(&mut self, ui: &mut egui::Ui, cx: &mut Cx<'_>) {
        let active = cx.document_path().map(Path::to_path_buf);
        let Some(tree) = self.tree() else {
            return;
        };
        ui.horizontal(|ui| {
            if ui
                .add(egui::Button::new(icons::ARROWS_CLOCKWISE).frame(false))
                .on_hover_text("Refresh")
                .clicked()
            {
                tree.refresh();
            }
            if ui
                .add(egui::Button::new(icons::FOLDER_PLUS).frame(false))
                .on_hover_text("New folder")
                .clicked()
            {
                let root = tree.root().to_path_buf();
                if let Err(e) = tree.new_folder(&root, ui.ctx().viewport_id()) {
                    cx.actions.error(e);
                }
            }
            if ui
                .add(egui::Button::new(icons::ARROWS_IN_SIMPLE).frame(false))
                .on_hover_text("Collapse folders")
                .clicked()
            {
                tree.collapse_all();
            }
        });
        for click in tree.show(ui, active.as_deref()) {
            match click {
                Click::Preview(path) => cx.actions.push(Action::OpenPathPreview(path)),
                Click::Open(path) => cx.actions.push(Action::OpenPath(path)),
                Click::OpenInNewWindow(path) => {
                    cx.actions.push(Action::OpenPathInNewWindow(path));
                }
                Click::Renamed { from, to } => {
                    self.file_renamed(&from, &to);
                    cx.actions.push(Action::Renamed { from, to });
                }
                Click::Deleted(path) => cx.actions.push(Action::Deleted(path)),
                Click::FindIn(dir) => {
                    self.shared.borrow_mut().grep_folder = Some(dir);
                    cx.actions.push(Action::RunCommand("grep.open".to_string()));
                }
                Click::Failed(message) => cx.actions.error(message),
            }
        }
    }

    /// The tree shows where the file in front is.
    fn on_event(&mut self, event: Event, cx: &mut Cx<'_>) {
        if !matches!(event, Event::ActiveDocumentChanged) {
            return;
        }
        let Some(path) = cx.document_path().map(Path::to_path_buf) else {
            return;
        };
        if let Some(tree) = self.tree() {
            tree.reveal(&path);
        }
    }

    fn status_text(&mut self, _cx: &mut Cx<'_>) -> Option<String> {
        self.name().map(|n| format!("Workspace: {n}"))
    }

    fn on_documents(&mut self, docs: &mut [Box<dyn DocumentView>], actions: &mut Actions) {
        self.sync(docs, false, actions);
    }

    fn keeps_on_exit(&mut self, doc: &mut dyn DocumentView) -> bool {
        self.active.is_some()
            && doc
                .as_any_mut()
                .downcast_mut::<TextDocument>()
                .is_some_and(|d| d.path().is_none() && d.view().document().len_bytes() > 0)
    }

    fn save_path(&mut self, doc: &mut dyn DocumentView) -> Option<PathBuf> {
        let folder = self.folder()?.to_path_buf();
        let doc = doc.as_any_mut().downcast_mut::<TextDocument>()?;
        if doc.path().is_some() || doc.view().document().len_bytes() == 0 {
            return None;
        }
        let id = doc.recovery_id().to_string();
        if let Some(to) = self.named.get(&id) {
            return Some(to.clone());
        }
        let bound = self.bound.get(&id);
        // The name the tab shows now, not the one of the last write: the
        // first line may have changed since, within the pause before the
        // next write, and saving under the old name would bring the old
        // title back. That name is the kept file's own when they still
        // match; otherwise the kept file goes once the tab is saved
        // (`let_go`). A kept file changed from outside means asking where.
        let name = match bound.and_then(|b| b.name.as_deref()) {
            Some(kept) if !self.untouched(kept, bound.and_then(|b| b.mtime)) => return None,
            kept => self.free_name(&tab_file_name(doc), kept),
        };
        Some(folder.join(name))
    }

    fn on_shutdown(&mut self, docs: &mut [Box<dyn DocumentView>]) {
        let mut actions = Actions::default();
        self.sync(docs, true, &mut actions);
    }

    fn on_frame(&mut self, _ctx: &egui::Context, _cx: &mut Cx<'_>) {
        let folder = self.folder().map(Path::to_path_buf);
        let mut shared = self.shared.borrow_mut();
        if shared.workspace_root != folder {
            shared.workspace_root = folder;
        }
    }

    fn save_state(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({ "active": self.active }))
    }

    fn load_state(&mut self, state: &serde_json::Value) {
        self.active = state
            .get("active")
            .and_then(|v| v.as_str())
            .map(PathBuf::from);
    }
}
