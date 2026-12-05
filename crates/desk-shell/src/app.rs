//! The running app.

use std::any::Any;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use desk_ui::theme::{self, Palette};
use eframe::egui;
use egui::RichText;

use crate::instance::OpenRequest;
use crate::menu::{MenuNode, build_tree};
use crate::plugin::{
    Action, Actions, CONTEXT_MENU, CommandSpec, ContextItem, Cx, DocumentProvider, DocumentView,
    Event, FileType, NoticeLevel, Plugin, Shortcut, WindowFlags,
};
use crate::settings::{self, Settings, ThemeChoice};

/// The menu that is always last; plugins add to it, the shell ends it.
const HELP_MENU: &str = "Help";

const TAB_NAME_CHARS: usize = 28;
/// A tab (its name, without the close button) is as wide as its name, but
/// never wider than this: a longer name is cut short with "…".
pub const TAB_MAX_WIDTH: f32 = 180.0;
/// ...and never narrower than this, so a one-letter name is still easy to hit.
pub const TAB_MIN_WIDTH: f32 = 36.0;
/// Space either side of a tab's name.
const TAB_PAD: f32 = 6.0;
/// Top-level menus that always exist and keep this order. A plugin's own menu
/// goes after them, before Help.
const FIXED_MENUS: [&str; 3] = ["File", "Edit", "View"];

pub struct ShellConfig {
    /// Used for the window title and, unless `config_name` says otherwise,
    /// the settings folder.
    pub app_name: &'static str,
    pub version: &'static str,
    pub plugins: Vec<Box<dyn Plugin>>,
    /// Files given on the command line.
    pub open_paths: Vec<PathBuf>,
    /// Settings to start from when this app has none of its own yet: how an
    /// app that had its own settings file moves onto the shell.
    pub initial_settings: Option<Settings>,
    /// Where settings live, when not in the usual place. For tests.
    pub settings_path: Option<PathBuf>,
}

struct LoadedPlugin {
    plugin: Box<dyn Plugin>,
    enabled: bool,
}

/// Where a file being opened goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Place {
    /// A tab of its own in the window.
    Tab,
    /// The preview tab ([`Action::OpenPathPreview`]).
    Preview,
    /// A new window ([`Action::OpenPathInNewWindow`]).
    NewWindow,
}

/// A file or folder renamed or deleted on disk by a plugin: the tabs
/// showing it follow, once every window is between frames.
enum FileChange {
    Renamed { from: PathBuf, to: PathBuf },
    Deleted(PathBuf),
}

struct PendingOpen {
    path: PathBuf,
    provider: usize,
    place: Place,
    rx: Receiver<Result<Box<dyn Any + Send>, String>>,
}

struct Notice {
    level: NoticeLevel,
    message: String,
    at: Instant,
}

/// What to do once every unsaved tab in the way has been dealt with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AfterClose {
    Tab,
    /// This window goes; the others stay.
    Window,
    /// Every window goes: the app ends.
    Quit,
}

/// An answer to "Save changes to …?".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseAnswer {
    Save,
    Discard,
    Cancel,
}

struct ClosePrompt {
    tab: usize,
    after: AfterClose,
}

/// A tab being dragged by its name.
struct TabDrag {
    tab: usize,
    /// Where the pointer was last seen, in this window's points. Kept when
    /// the pointer leaves the window, which is where a tab is let go to split
    /// it off.
    last_pos: Option<egui::Pos2>,
}

/// What letting go of a dragged tab would do. Worked out the same way for
/// what shows while dragging and for the drop itself, so the two never
/// disagree.
#[derive(Clone, Debug, PartialEq)]
enum DropOutcome {
    /// Along its own row, into this gap.
    Reorder { gap: usize },
    /// Inside its own window, off the tab row: nothing happens.
    StayInside,
    /// Outside, over none of our windows, but it is the window's only tab:
    /// nothing happens.
    OnlyTab,
    /// Into another window (by index), at this gap of its row.
    ToWindow { window: usize, gap: usize },
    /// A window of its own, with its corner here on the screen.
    Split { pos: egui::Pos2, size: egui::Vec2 },
}

/// A window a dragged tab would land in, for that window to show it.
struct DropTarget {
    window: egui::ViewportId,
    gap: usize,
    title: String,
}

/// What follows the pointer outside the window a tab is dragged from, where
/// that window cannot draw.
#[derive(Clone, PartialEq)]
struct DragLabel {
    /// Top-left corner on the screen, in points.
    pos: egui::Pos2,
    outcome: LabelKind,
    title: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LabelKind {
    NewWindow,
    AddToWindow,
    Nothing,
}

/// A tab going to another window, done at the start of the next frame: the
/// window it leaves is still being drawn when it is let go.
enum TabMove {
    ToWindow {
        from: egui::ViewportId,
        tab: usize,
        to: egui::ViewportId,
        at: usize,
    },
    /// Into a window of its own.
    Split {
        from: egui::ViewportId,
        tab: usize,
        /// Where the new window goes on the screen, in points.
        pos: Option<egui::Pos2>,
        size: Option<egui::Vec2>,
    },
}

/// One window: its tabs and everything drawn around them. Plugins and
/// settings are the app's, shared by every window.
#[expect(clippy::struct_excessive_bools, reason = "legacy")]
struct ShellWindow {
    /// [`egui::ViewportId::ROOT`] for the window the app started with, which
    /// is the one that cannot close without ending the app.
    id: egui::ViewportId,
    docs: Vec<Box<dyn DocumentView>>,
    active: Option<usize>,
    pending: Vec<PendingOpen>,
    notice: Option<Notice>,
    panel: Option<&'static str>,
    /// The plugin sidebar on the left was closed in this window.
    sidebar_hidden: bool,
    /// The file the preview tab shows: the tab the next preview takes
    /// over. It stops being one once edited or opened any other way.
    preview: Option<PathBuf>,
    focus_document: bool,
    palette_open: bool,
    palette_query: String,
    palette_cursor: usize,
    settings_open: bool,
    about_open: bool,
    close_prompt: Option<ClosePrompt>,
    /// Options plugins keep per window ([`WindowFlags`]).
    flags: WindowFlags,
    /// Its close button was pressed while other windows are open, and it
    /// waits on the prompts.
    closing: bool,
    /// Finished with: removed at the start of the next frame.
    retire: bool,
    last_title: String,
    /// How a window split off from another first appears. Kept unchanged,
    /// since egui moves the window again whenever this changes.
    builder: Option<egui::ViewportBuilder>,
    /// The window's inside and outside on the screen, in points, as of its
    /// last frame. `None` without a real window (tests).
    inner_rect: Option<egui::Rect>,
    outer_rect: Option<egui::Rect>,
    /// The tab row and each tab in it, in this window's points.
    tab_bar: egui::Rect,
    tab_rects: Vec<egui::Rect>,
    /// The tab row was last scrolled for this: the tab in front, how many
    /// tabs, how many still loading. When it changes, the row scrolls to
    /// show the tab in front (or the file that just started loading).
    revealed: Option<(Option<usize>, usize, usize)>,
    drag: Option<TabDrag>,
    bring_to_front: bool,
    /// Move here on the next frame: the first window taking the place of
    /// another that closed.
    move_to: Option<(egui::Pos2, egui::Vec2)>,
}

impl ShellWindow {
    fn new(id: egui::ViewportId) -> Self {
        Self {
            id,
            docs: Vec::new(),
            active: None,
            pending: Vec::new(),
            notice: None,
            panel: None,
            sidebar_hidden: false,
            preview: None,
            focus_document: true,
            palette_open: false,
            palette_query: String::new(),
            palette_cursor: 0,
            settings_open: false,
            about_open: false,
            close_prompt: None,
            flags: WindowFlags::default(),
            closing: false,
            retire: false,
            last_title: String::new(),
            builder: None,
            inner_rect: None,
            outer_rect: None,
            tab_bar: egui::Rect::NOTHING,
            tab_rects: Vec::new(),
            revealed: None,
            drag: None,
            bring_to_front: false,
            move_to: None,
        }
    }

    /// The one blank page a window starts with, which a file takes over.
    fn is_blank(&self) -> bool {
        self.docs.len() == 1 && self.docs[0].path().is_none() && !self.docs[0].is_dirty()
    }

    /// Where a tab let go at `x` (this window's points) goes in the row.
    fn insert_index(&self, x: f32) -> usize {
        insert_index(&self.tab_rects, x)
    }

    /// Whether `pos` (this window's points) is on the tab row, give or take.
    fn on_tab_bar(&self, pos: egui::Pos2) -> bool {
        self.tab_bar.expand2(egui::vec2(0.0, 12.0)).contains(pos)
    }
}

pub struct ShellApp {
    app_name: &'static str,
    version: &'static str,
    plugins: Vec<LoadedPlugin>,
    providers: Vec<Box<dyn DocumentProvider>>,
    /// Which plugin brought each entry of `providers`.
    provider_owner: Vec<usize>,
    commands: Vec<CommandSpec>,
    /// Which plugin owns each entry of `commands`; `None` for the shell's own.
    command_owner: Vec<Option<usize>>,
    /// Whether each entry of `commands` applies to the active document.
    /// Worked out once a frame, rather than per menu item drawn.
    command_visible: Vec<bool>,
    /// Whether each entry of `commands` would do anything now, as its owner
    /// says ([`Plugin::can_run`]). Worked out with `command_visible`.
    command_ready: Vec<bool>,
    context_items: Vec<ContextItem>,
    menu_tree: MenuNode,
    /// Commands that can go on the toolbar: those with a place in the
    /// menus, in menu-bar order.
    toolbar_order: Vec<usize>,
    /// The window being worked on: drawn now, or the one in front between
    /// frames. Everything about "the active document" means its.
    win: ShellWindow,
    /// Every window, in the order they opened, the first window first. The
    /// slot at `cur` holds an empty stand-in while its window is in `win`.
    windows: Vec<ShellWindow>,
    cur: usize,
    /// The window last in front: where a second launch's files go.
    last_used: egui::ViewportId,
    window_serial: u64,
    window_icon: Option<Arc<egui::IconData>>,
    tab_moves: Vec<TabMove>,
    /// Documents to give windows of their own at the start of the next frame.
    new_windows: Vec<Box<dyn DocumentView>>,
    file_changes: Vec<FileChange>,
    /// The window a dragged tab is over, if it is over another one.
    drop_target: Option<DropTarget>,
    /// Shown next to the pointer while it is outside the dragged tab's window.
    drag_label: Option<DragLabel>,
    /// Files from later launches of the app.
    requests: Option<Receiver<OpenRequest>>,
    actions: Actions,
    settings: Settings,
    settings_path: PathBuf,
    /// Closing every window was asked for and waits on the prompts.
    quitting: bool,
    /// Every prompt is answered and plugins have been told: the app ends.
    exiting: bool,
    /// The tabs as they were when closing began: prompts remove them one by
    /// one, and the next launch still has to find them.
    tabs_at_close: Option<Vec<PathBuf>>,
    applied_look: Option<(f32, ThemeChoice)>,
    applied_font: Option<settings::FontSetting>,
    applied_display: Option<crate::plugin::Display>,
    /// The choices as last written to disk.
    saved_choices: settings::Choices,
    last_dark: Option<bool>,
    last_tick: Instant,
    untitled_counter: u32,
}

impl ShellApp {
    pub fn new(cc: &eframe::CreationContext<'_>, config: ShellConfig) -> Self {
        Self::with_context(&cc.egui_ctx, config)
    }

    /// Everything `new` does, without needing a window: tests run the whole
    /// app on a headless context this way.
    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub fn with_context(ctx: &egui::Context, config: ShellConfig) -> Self {
        let settings_path = config
            .settings_path
            .clone()
            .unwrap_or_else(|| settings::settings_path(config.app_name));
        let settings = if settings_path.exists() {
            Settings::load(&settings_path)
        } else {
            config.initial_settings.unwrap_or_default()
        };
        // ⚠ Before the first frame, not in it: new fonts only take effect on
        // the frame after `set_fonts`, and the first frame already draws with
        // the app's own font families (a panel heading, the first screen).
        desk_ui::fonts::install(ctx, settings.font.choice());
        let applied_font = Some(settings.font);
        let saved_choices = settings.choices();

        let mut plugins = Vec::new();
        let mut providers = Vec::new();
        let mut provider_owner = Vec::new();
        for mut plugin in config.plugins {
            let info = plugin.info();
            let enabled = info.required
                || settings
                    .plugin_enabled
                    .get(info.id)
                    .copied()
                    .unwrap_or(info.default_enabled);
            if let Some(state) = settings.plugin_state.get(info.id) {
                plugin.load_state(state);
            }
            // Document kinds stay registered when a plugin is off: tabs already
            // open from it must not lose their code. They only stop opening
            // new files (see `provider_on`).
            let own = plugin.providers();
            provider_owner.resize(provider_owner.len() + own.len(), plugins.len());
            providers.extend(own);
            plugins.push(LoadedPlugin { plugin, enabled });
        }

        let mut app = Self {
            app_name: config.app_name,
            version: config.version,
            plugins,
            providers,
            provider_owner,
            commands: Vec::new(),
            command_owner: Vec::new(),
            command_visible: Vec::new(),
            command_ready: Vec::new(),
            context_items: Vec::new(),
            menu_tree: MenuNode::default(),
            toolbar_order: Vec::new(),
            win: ShellWindow::new(egui::ViewportId::ROOT),
            windows: vec![ShellWindow::new(egui::ViewportId::ROOT)],
            cur: 0,
            last_used: egui::ViewportId::ROOT,
            window_serial: 0,
            window_icon: None,
            tab_moves: Vec::new(),
            new_windows: Vec::new(),
            file_changes: Vec::new(),
            drop_target: None,
            drag_label: None,
            requests: None,
            actions: Actions::default(),
            settings,
            settings_path,
            quitting: false,
            exiting: false,
            tabs_at_close: None,
            applied_look: None,
            applied_font,
            applied_display: None,
            saved_choices,
            last_dark: None,
            last_tick: Instant::now(),
            untitled_counter: 0,
        };
        app.rebuild_commands();
        for i in 0..app.plugins.len() {
            if app.plugins[i].enabled {
                app.with_plugin(i, |plugin, cx| plugin.on_enable(cx));
            }
        }

        let mut to_open: Vec<PathBuf> = Vec::new();
        if app.settings.reopen_tabs {
            to_open.extend(
                app.settings
                    .open_tabs
                    .iter()
                    .filter(|p| p.exists())
                    .cloned(),
            );
        }
        to_open.extend(config.open_paths);
        for path in to_open {
            app.open_path(path, Place::Tab, ctx);
        }
        // A text editor starts on a blank page. A kind of document with no
        // such thing leaves the first screen showing instead.
        if app.win.pending.is_empty() {
            app.new_document();
        }
        app
    }

    fn rebuild_commands(&mut self) {
        let can_create = (0..self.providers.len())
            .any(|i| self.provider_on(i) && self.providers[i].can_create());
        let mut commands = shell_commands();
        commands.retain(|c| can_create || c.id != "shell.new");
        let mut owners = vec![None; commands.len()];
        for (index, loaded) in self.plugins.iter().enumerate() {
            if loaded.enabled {
                let own = loaded.plugin.commands();
                owners.resize(owners.len() + own.len(), Some(index));
                commands.extend(own);
            }
        }
        self.menu_tree = build_tree(&commands, &FIXED_MENUS);
        // As the menu bar shows them: Help last.
        self.toolbar_order.clear();
        let menus = &self.menu_tree.children;
        let help = menus.iter().filter(|m| m.name == HELP_MENU);
        for menu in menus.iter().filter(|m| m.name != HELP_MENU).chain(help) {
            collect_menu_commands(menu, &mut self.toolbar_order);
        }
        self.commands = commands;
        self.command_owner = owners;
        self.refresh_visible();
    }

    /// Work out which commands apply and which can run. Returns whether
    /// either changed since last time.
    fn refresh_visible(&mut self) -> bool {
        let mut visible = Vec::with_capacity(self.commands.len());
        let mut ready = Vec::with_capacity(self.commands.len());
        for (spec, owner) in self.commands.iter().zip(&self.command_owner) {
            let (shown, can_run) = match owner {
                None => (true, true),
                Some(index) => {
                    let plugin = &self.plugins[*index].plugin;
                    let doc = self.win.active.and_then(|a| self.win.docs.get_mut(a));
                    let mut cx = Cx::new(&mut self.actions, doc);
                    let shown = plugin.applies(&spec.id, &mut cx);
                    (shown, shown && plugin.can_run(&spec.id, &mut cx))
                }
            };
            visible.push(shown);
            ready.push(can_run);
        }
        let changed = visible != self.command_visible || ready != self.command_ready;
        self.command_visible = visible;
        self.command_ready = ready;
        self.context_items = self
            .commands
            .iter()
            .zip(&self.command_visible)
            .filter(|(c, shown)| **shown && c.menu == Some(CONTEXT_MENU))
            .map(|(c, _)| ContextItem {
                id: c.id.clone(),
                title: c.title.clone(),
            })
            .collect();
        changed
    }

    /// Whether a command is on offer right now.
    pub fn is_command_available(&self, id: &str) -> bool {
        self.commands
            .iter()
            .zip(&self.command_visible)
            .any(|(c, shown)| c.id == id && *shown)
    }

    /// Tabs in the window in front.
    pub fn document_count(&self) -> usize {
        self.win.docs.len()
    }

    /// Files still loading, in every window.
    pub fn pending_count(&self) -> usize {
        (0..self.windows.len())
            .map(|i| self.window(i).pending.len())
            .sum()
    }

    /// The options of window `window` (see [`WindowFlags`]).
    pub fn window_flags(&self, window: usize) -> &WindowFlags {
        &self.window(window).flags
    }

    /// Whether some window is asking about unsaved changes.
    pub fn is_prompting(&self) -> bool {
        (0..self.windows.len()).any(|i| self.window(i).close_prompt.is_some())
    }

    /// Whether closing has begun and is not over: some window asks, or a
    /// window or the whole app is stepping through its unsaved tabs.
    fn is_closing(&self) -> bool {
        self.quitting
            || (0..self.windows.len()).any(|i| {
                let window = self.window(i);
                window.close_prompt.is_some() || window.closing
            })
    }

    /// Whether a plugin sidebar shows in the window in use.
    pub fn sidebar_shown(&self) -> bool {
        !self.win.sidebar_hidden && self.sidebar_plugin().is_some()
    }

    /// The preview tab of the window in use, while it has no changes.
    pub fn preview_tab_index(&self) -> Option<usize> {
        self.preview_tab()
    }

    /// The side panel showing, by plugin id.
    pub fn open_panel(&self) -> Option<&'static str> {
        self.win.panel
    }

    /// The active document, if it is a `T`.
    pub fn active_document<T: DocumentView>(&mut self) -> Option<&mut T> {
        let doc = self.win.docs.get_mut(self.win.active?)?;
        doc.as_any_mut().downcast_mut::<T>()
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn active_title(&self) -> Option<String> {
        self.win.docs.get(self.win.active?).map(|d| d.title())
    }

    pub fn request_open(&mut self, path: PathBuf) {
        self.actions.push(Action::OpenPath(path));
    }

    /// Do what a plugin asks, as if it had pushed `action`.
    pub fn request(&mut self, action: Action) {
        self.actions.push(action);
    }

    /// As a single click on a file in the sidebar's tree.
    pub fn request_preview(&mut self, path: PathBuf) {
        self.actions.push(Action::OpenPathPreview(path));
    }

    /// As a double click on a tab.
    pub fn pin_preview(&mut self) {
        self.win.preview = None;
    }

    /// Take files from later launches of the app (see [`crate::instance`]).
    /// Each request opens in the window last in front, which comes forward.
    pub fn accept_requests(&mut self, requests: Receiver<OpenRequest>) {
        self.requests = Some(requests);
    }

    /// The icon for windows split off from the first one, which gets its
    /// own from the app's native options.
    pub fn set_window_icon(&mut self, icon: Arc<egui::IconData>) {
        self.window_icon = Some(icon);
    }

    /// Close normally: what the window's close button does once every
    /// unsaved tab has been dealt with. For tests.
    pub fn shut_down(&mut self) {
        self.exiting = true;
        self.persist();
    }

    /// The last notice shown, for tests and for nothing else.
    pub fn last_notice(&self) -> Option<&str> {
        self.win.notice.as_ref().map(|n| n.message.as_str())
    }

    // ---- windows, for tests: what dragging a tab and the close buttons do --

    pub fn window_count(&self) -> usize {
        self.windows.len()
    }

    /// The tab names of a window, by its place in [`ShellApp::window_count`].
    pub fn tab_titles(&self, window: usize) -> Vec<String> {
        self.window(window).docs.iter().map(|d| d.title()).collect()
    }

    /// Where the current window's tabs were drawn last frame, name and close
    /// button together.
    pub fn tab_rects(&self) -> &[egui::Rect] {
        &self.win.tab_rects
    }

    /// Which window is in front.
    pub fn front_window(&self) -> usize {
        self.window_index(self.last_used).unwrap_or(0)
    }

    /// Bring a window to the front, as clicking it does.
    pub fn use_window(&mut self, window: usize) {
        if window < self.windows.len() {
            self.switch_to(window);
            self.last_used = self.win.id;
            self.emit(Event::ActiveDocumentChanged);
        }
    }

    /// Drag a tab along its own row: `to` is the gap it is let go in, 0
    /// before the first tab.
    pub fn move_tab(&mut self, window: usize, from: usize, to: usize) {
        if window < self.windows.len() {
            self.switch_to(window);
            self.reorder_tab(from, to);
        }
    }

    /// Drag a tab out of its window and let go over another one.
    pub fn move_tab_to_window(&mut self, window: usize, tab: usize, to: usize, at: usize) {
        if window < self.windows.len() && to < self.windows.len() && window != to {
            let tab_move = TabMove::ToWindow {
                from: self.window(window).id,
                tab,
                to: self.window(to).id,
                at,
            };
            self.apply_tab_move(tab_move);
            self.retire_windows(None);
        }
    }

    /// Drag a tab out of its window and let go where there is none.
    pub fn split_tab(&mut self, window: usize, tab: usize) {
        if window < self.windows.len() {
            let tab_move = TabMove::Split {
                from: self.window(window).id,
                tab,
                pos: None,
                size: None,
            };
            self.apply_tab_move(tab_move);
            self.retire_windows(None);
        }
    }

    /// A window's close button.
    pub fn close_window_at(&mut self, window: usize) {
        if window < self.windows.len() {
            self.switch_to(window);
            self.on_close_button();
        }
    }

    // ---- windows ----------------------------------------------------------

    fn window(&self, i: usize) -> &ShellWindow {
        if i == self.cur {
            &self.win
        } else {
            &self.windows[i]
        }
    }

    fn window_index(&self, id: egui::ViewportId) -> Option<usize> {
        (0..self.windows.len()).find(|&i| self.window(i).id == id)
    }

    /// Run `f` with every window in `windows` (and a stand-in in `win`), then
    /// make the window at the index it returns the current one.
    fn with_windows_parked<R>(&mut self, f: impl FnOnce(&mut Self) -> (usize, R)) -> R {
        std::mem::swap(&mut self.win, &mut self.windows[self.cur]);
        let (next, result) = f(self);
        self.cur = next.min(self.windows.len() - 1);
        std::mem::swap(&mut self.win, &mut self.windows[self.cur]);
        result
    }

    fn switch_to(&mut self, i: usize) {
        if i != self.cur && i < self.windows.len() {
            self.with_windows_parked(|_| (i, ()));
        }
    }

    fn switch_to_front(&mut self) {
        let front = self.front_window();
        self.switch_to(front);
    }

    /// Lend every open document, in every window, as one list: first window
    /// first, each in tab order. For plugin calls that are about all of them.
    fn with_all_docs<R>(
        &mut self,
        f: impl FnOnce(&mut [LoadedPlugin], &mut [Box<dyn DocumentView>], &mut Actions) -> R,
    ) -> R {
        let cur = self.cur;
        let mut counts = Vec::with_capacity(self.windows.len());
        let mut all: Vec<Box<dyn DocumentView>> = Vec::new();
        for (i, window) in self.windows.iter_mut().enumerate() {
            let docs = if i == cur {
                &mut self.win.docs
            } else {
                &mut window.docs
            };
            counts.push(docs.len());
            all.append(docs);
        }
        let result = f(&mut self.plugins, &mut all, &mut self.actions);
        let mut rest = all.into_iter();
        for ((i, window), count) in self.windows.iter_mut().enumerate().zip(counts) {
            let docs = if i == cur {
                &mut self.win.docs
            } else {
                &mut window.docs
            };
            docs.extend(rest.by_ref().take(count));
        }
        result
    }

    fn new_window_id(&mut self) -> egui::ViewportId {
        self.window_serial += 1;
        egui::ViewportId::from_hash_of(("desk_shell_window", self.window_serial))
    }

    /// Remove the tab from the current window, without the blank page that
    /// closing the last tab leaves.
    fn take_tab(&mut self, index: usize) -> Option<Box<dyn DocumentView>> {
        if index >= self.win.docs.len() {
            return None;
        }
        let doc = self.win.docs.remove(index);
        let next = match self.win.active {
            _ if self.win.docs.is_empty() => None,
            Some(a) if a > index => Some(a - 1),
            Some(a) => Some(a.min(self.win.docs.len() - 1)),
            None => None,
        };
        self.set_active(next);
        Some(doc)
    }

    fn reorder_tab(&mut self, from: usize, to: usize) {
        let len = self.win.docs.len();
        if from >= len {
            return;
        }
        let to = to.min(len);
        let doc = self.win.docs.remove(from);
        let at = if to > from { to - 1 } else { to };
        self.win.docs.insert(at, doc);
        if let Some(active) = self.win.active {
            self.win.active = Some(moved_index(active, from, at));
        }
    }

    fn apply_tab_move(&mut self, tab_move: TabMove) {
        let (from, tab) = match &tab_move {
            TabMove::ToWindow { from, tab, .. } | TabMove::Split { from, tab, .. } => (*from, *tab),
        };
        let Some(source) = self.window_index(from) else {
            return;
        };
        self.switch_to(source);
        let size = self.win.inner_rect.map(|r| r.size());
        let Some(doc) = self.take_tab(tab) else {
            return;
        };
        if self.win.docs.is_empty() {
            self.win.retire = true;
        }
        match tab_move {
            TabMove::ToWindow { to, at, .. } => {
                let Some(target) = self.window_index(to) else {
                    // Gone meanwhile: the tab gets a window of its own.
                    self.open_window_with(doc, None, size);
                    return;
                };
                self.switch_to(target);
                let at = if self.win.is_blank() {
                    self.win.docs.clear();
                    0
                } else {
                    at.min(self.win.docs.len())
                };
                self.win.docs.insert(at, doc);
                self.win.bring_to_front = true;
                self.last_used = self.win.id;
                self.set_active(Some(at));
            }
            TabMove::Split {
                pos, size: wanted, ..
            } => self.open_window_with(doc, pos, wanted.or(size)),
        }
    }

    /// A new window holding one tab. `pos` is where it goes on the screen;
    /// `None` leaves it to the system.
    fn open_window_with(
        &mut self,
        doc: Box<dyn DocumentView>,
        pos: Option<egui::Pos2>,
        size: Option<egui::Vec2>,
    ) {
        let id = self.new_window_id();
        let size = size.unwrap_or(egui::vec2(
            self.settings.window_size.0,
            self.settings.window_size.1,
        ));
        let mut builder = egui::ViewportBuilder::default()
            .with_title(self.app_name)
            .with_inner_size(size)
            .with_min_inner_size([720.0, 420.0])
            .with_drag_and_drop(true);
        if let Some(pos) = pos {
            builder = builder.with_position(pos);
        }
        if let Some(icon) = &self.window_icon {
            builder = builder.with_icon(icon.clone());
        }
        let mut window = ShellWindow::new(id);
        // Split off from the window in front: it looks the same to start with.
        window.flags = self.win.flags.clone();
        window.builder = Some(builder);
        window.docs.push(doc);
        self.with_windows_parked(|app| {
            app.windows.push(window);
            (app.windows.len() - 1, ())
        });
        self.last_used = id;
        self.set_active(Some(0));
    }

    /// Remove the windows that are done with. The first window cannot close
    /// without ending the app, so it takes over the next window instead and
    /// moves to where that one was.
    fn retire_windows(&mut self, ctx: Option<&egui::Context>) {
        while let Some(i) = (0..self.windows.len()).find(|&i| self.window(i).retire) {
            if self.windows.len() == 1 {
                // Closing the last window ends the app; its tabs were asked
                // about as they closed.
                self.switch_to(0);
                self.win.retire = false;
                self.exiting = true;
                self.persist();
                if let Some(ctx) = ctx {
                    ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
                }
                return;
            }
            let front = self.last_used;
            let last_used = self.with_windows_parked(|app| {
                let gone = app.windows.remove(i);
                let mut front = front;
                if i == 0 {
                    let mut next = app.windows.remove(0);
                    if front == next.id {
                        front = egui::ViewportId::ROOT;
                    }
                    next.id = egui::ViewportId::ROOT;
                    next.builder = None;
                    next.last_title.clear();
                    if let (Some(outer), Some(inner)) = (next.outer_rect, next.inner_rect) {
                        next.move_to = Some((outer.min, inner.size()));
                    }
                    app.windows.insert(0, next);
                } else if front == gone.id {
                    front = egui::ViewportId::ROOT;
                }
                (0, front)
            });
            self.last_used = last_used;
            // Gone with the window's tabs: plugins look at what is active now.
            self.switch_to_front();
            self.emit(Event::ActiveDocumentChanged);
        }
    }

    /// Later launches. With files, they go into the window in front, which
    /// comes forward; with none, the launch gets a new window of its own.
    fn take_requests(&mut self, ctx: &egui::Context) {
        let Some(requests) = &self.requests else {
            return;
        };
        let got: Vec<OpenRequest> = requests.try_iter().collect();
        for request in got {
            self.switch_to_front();
            if request.paths.is_empty()
                && let Some(doc) = self.blank_document()
            {
                self.open_window_with(doc, None, None);
            }
            for path in request.paths {
                self.open_path(path, Place::Tab, ctx);
            }
            self.win.bring_to_front = true;
        }
    }

    /// The close button of the current window, or a request to close it.
    /// Returns whether to let the window go now.
    fn on_close_button(&mut self) -> bool {
        if self.exiting {
            return true;
        }
        if self.windows.len() > 1 {
            self.begin_close_window();
            return false;
        }
        if self.quitting {
            return false;
        }
        if self.first_tab_to_ask_anywhere() {
            self.start_quit();
            return false;
        }
        self.exiting = true;
        self.persist();
        true
    }

    /// One window of several closing: like closing each of its tabs, so
    /// every unsaved one is asked about. What a plugin keeps across closing
    /// is kept across the app ending, which this is not.
    fn begin_close_window(&mut self) {
        if self.quitting || self.win.closing {
            return;
        }
        self.win.closing = true;
        self.continue_close_window();
    }

    fn continue_close_window(&mut self) {
        match self.win.docs.iter().position(|d| d.is_dirty()) {
            Some(tab) => {
                self.set_active(Some(tab));
                self.win.close_prompt = Some(ClosePrompt {
                    tab,
                    after: AfterClose::Window,
                });
            }
            None => self.win.retire = true,
        }
    }

    /// Close every window: the last window's close button, or a plugin
    /// asking ([`Action::Quit`]).
    fn start_quit(&mut self) {
        if self.quitting || self.exiting {
            return;
        }
        self.quitting = true;
        self.tabs_at_close = Some(self.open_tab_paths());
    }

    /// Step through the unsaved tabs of every window one prompt at a time,
    /// then end the app.
    fn continue_quit(&mut self, ctx: &egui::Context) {
        if !self.quitting || self.exiting || self.is_prompting() {
            return;
        }
        for i in 0..self.windows.len() {
            self.switch_to(i);
            if let Some(tab) = first_to_ask(&mut self.plugins, &mut self.win.docs) {
                self.set_active(Some(tab));
                self.win.close_prompt = Some(ClosePrompt {
                    tab,
                    after: AfterClose::Quit,
                });
                self.win.bring_to_front = true;
                self.last_used = self.win.id;
                return;
            }
        }
        self.switch_to(0);
        self.exiting = true;
        self.persist();
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
    }

    fn with_plugin(&mut self, index: usize, f: impl FnOnce(&mut dyn Plugin, &mut Cx<'_>)) {
        let doc = self.win.active.and_then(|a| self.win.docs.get_mut(a));
        let mut cx = Cx::new(&mut self.actions, doc);
        f(self.plugins[index].plugin.as_mut(), &mut cx);
    }

    fn emit(&mut self, event: Event) {
        for i in 0..self.plugins.len() {
            if self.plugins[i].enabled {
                self.with_plugin(i, |plugin, cx| plugin.on_event(event, cx));
            }
        }
    }

    fn set_active(&mut self, index: Option<usize>) {
        self.win.active = index;
        self.win.focus_document = true;
        self.emit(Event::ActiveDocumentChanged);
    }

    // ---- documents ------------------------------------------------------

    fn new_document(&mut self) {
        if let Some(doc) = self.blank_document() {
            self.win.docs.push(doc);
            self.set_active(Some(self.win.docs.len() - 1));
        }
    }

    /// A new Untitled document, numbered after every one open in any window.
    fn blank_document(&mut self) -> Option<Box<dyn DocumentView>> {
        // Tabs brought back from last time may already use the next number.
        let title = loop {
            self.untitled_counter += 1;
            let title = format!("Untitled {}", self.untitled_counter);
            let taken = (0..self.windows.len())
                .any(|i| self.window(i).docs.iter().any(|d| d.given_title() == title));
            if !taken {
                break title;
            }
        };
        (0..self.providers.len())
            .filter(|&i| self.provider_on(i))
            .find_map(|i| self.providers[i].new_empty(&title))
    }

    /// Whether a document kind may open new files: its plugin is on.
    /// What the open dialog lists: all files first, then each enabled kind's own types.
    /// The folder the open dialog starts in: the active tab's file's folder,
    /// or, for a new document a plugin keeps in a file (a workspace's), that
    /// file's folder. `None` leaves it to the system.
    pub fn open_dialog_dir(&mut self) -> Option<PathBuf> {
        let doc = self.win.docs.get_mut(self.win.active?)?;
        if let Some(path) = doc.path() {
            return path.parent().map(Path::to_path_buf);
        }
        let kept = self
            .plugins
            .iter_mut()
            .filter(|p| p.enabled)
            .find_map(|p| p.plugin.save_path(doc.as_mut()))?;
        kept.parent().map(Path::to_path_buf)
    }

    pub fn open_filters(&self) -> Vec<FileType> {
        let mut filters = vec![all_files()];
        for (i, provider) in self.providers.iter().enumerate() {
            if !self.provider_on(i) {
                continue;
            }
            for t in provider.file_types() {
                if !filters.contains(&t) {
                    filters.push(t);
                }
            }
        }
        filters
    }

    fn provider_on(&self, provider: usize) -> bool {
        self.provider_owner
            .get(provider)
            .is_some_and(|&owner| self.plugins[owner].enabled)
    }

    /// Reopen as another kind. Refuses rather than dropping unsaved changes.
    fn open_path_as(&mut self, path: PathBuf, kind: &'static str, ctx: &egui::Context) {
        let Some(provider) = self.providers.iter().position(|p| p.kind() == kind) else {
            return;
        };
        if !self.provider_on(provider) {
            let name = self.plugins[self.provider_owner[provider]]
                .plugin
                .info()
                .name;
            self.actions.error(format!(
                "{name} is switched off. Turn it on in Settings ▸ Plugins to open files this way."
            ));
            return;
        }
        if let Some(existing) = self.win.docs.iter().position(|d| d.path() == Some(&path)) {
            if self.win.docs[existing].is_dirty() {
                self.actions
                    .error("Save the file before opening it another way.");
                return;
            }
            self.win.docs.remove(existing);
            self.win.active = None;
        }
        self.start_open(path, provider, Place::Tab, ctx);
    }

    fn start_open(&mut self, path: PathBuf, provider: usize, place: Place, ctx: &egui::Context) {
        let job = self.providers[provider].load(&path);
        let (tx, rx) = channel();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(job());
            repaint.request_repaint();
        });
        self.win.pending.push(PendingOpen {
            path,
            provider,
            place,
            rx,
        });
    }

    /// Open `path`, or show it where it is open already. A preview goes
    /// into the preview tab; anything else keeps the file's tab for good.
    fn open_path(&mut self, path: PathBuf, place: Place, ctx: &egui::Context) {
        if place != Place::Preview {
            if self.win.preview.as_ref() == Some(&path) {
                self.win.preview = None;
            }
            for pending in self.win.pending.iter_mut().filter(|p| p.path == path) {
                if pending.place == Place::Preview {
                    pending.place = Place::Tab;
                }
            }
        }
        // Open already, in this window or another: show it where it is.
        let open = (0..self.windows.len()).find_map(|i| {
            let docs = &self.window(i).docs;
            docs.iter()
                .position(|d| d.path() == Some(&path))
                .map(|tab| (i, tab))
        });
        // For a window of its own: its tab moves out, unless it is alone in
        // its window already.
        if place == Place::NewWindow
            && let Some((i, tab)) = open
            && self.window(i).docs.len() > 1
        {
            self.tab_moves.push(TabMove::Split {
                from: self.window(i).id,
                tab,
                pos: None,
                size: None,
            });
            return;
        }
        if let Some((i, existing)) = open {
            if i == self.cur {
                self.set_active(Some(existing));
            } else {
                let window = &mut self.windows[i];
                window.active = Some(existing);
                window.focus_document = true;
                window.bring_to_front = true;
            }
            return;
        }
        let loading =
            (0..self.windows.len()).any(|i| self.window(i).pending.iter().any(|p| p.path == path));
        if loading {
            return;
        }
        let best = self
            .providers
            .iter()
            .enumerate()
            .filter(|(i, _)| self.provider_on(*i))
            .map(|(i, p)| (i, p.bid(&path)))
            .filter(|(_, bid)| *bid > 0)
            .max_by_key(|(_, bid)| *bid);
        let Some((provider, _)) = best else {
            self.actions
                .error(format!("No plugin can open {}", path.display()));
            return;
        };
        self.start_open(path, provider, place, ctx);
    }

    /// The tab showing the preview, while it has no changes.
    fn preview_tab(&self) -> Option<usize> {
        let path = self.win.preview.as_ref()?;
        self.win
            .docs
            .iter()
            .position(|d| d.path() == Some(path) && !d.is_dirty())
    }

    /// The preview tab ends once edited, closed or moved to another window.
    fn settle_preview(&mut self) {
        let Some(path) = self.win.preview.clone() else {
            return;
        };
        let shown = self.win.docs.iter().find(|d| d.path() == Some(&path));
        let loading = self
            .win
            .pending
            .iter()
            .any(|p| p.place == Place::Preview && p.path == path);
        if shown.is_some_and(|d| d.is_dirty()) || (shown.is_none() && !loading) {
            self.win.preview = None;
        }
    }

    fn poll_pending(&mut self) {
        let mut i = 0;
        while i < self.win.pending.len() {
            match self.win.pending[i].rx.try_recv() {
                Ok(result) => {
                    let done = self.win.pending.remove(i);
                    match result {
                        Ok(loaded) => {
                            self.settings.remember_recent(&done.path);
                            let doc = self.providers[done.provider].finish(loaded);
                            match done.place {
                                Place::Preview => self.put_in_preview(doc, done.path),
                                Place::Tab => self.replace_blank_or_push(doc),
                                // Between frames: a window cannot open in the
                                // middle of another's.
                                Place::NewWindow => self.new_windows.push(doc),
                            }
                        }
                        Err(e) => self
                            .actions
                            .error(format!("Could not open {}: {e}", done.path.display())),
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => i += 1,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    let done = self.win.pending.remove(i);
                    self.actions
                        .error(format!("Could not open {}", done.path.display()));
                }
            }
        }
    }

    /// Make every window's tabs follow a file or folder renamed or deleted
    /// on disk. A renamed file's tab takes the new name; one whose kind
    /// cannot follow opens again from there. A deleted file's tab closes,
    /// unless it has unsaved changes, which stay to be saved somewhere.
    fn apply_file_change(&mut self, change: FileChange, ctx: &egui::Context) {
        let front = self.cur;
        for i in 0..self.windows.len() {
            self.switch_to(i);
            let mut tab = self.win.docs.len();
            while tab > 0 {
                tab -= 1;
                let Some(old) = self.win.docs[tab].path().map(Path::to_path_buf) else {
                    continue;
                };
                match &change {
                    FileChange::Deleted(path) if old.starts_with(path) => {
                        if !self.win.docs[tab].is_dirty() {
                            self.remove_tab(tab);
                        }
                    }
                    FileChange::Renamed { from, to } if old.starts_with(from) => {
                        let Ok(rest) = old.strip_prefix(from) else {
                            continue;
                        };
                        let new = if rest.as_os_str().is_empty() {
                            to.clone()
                        } else {
                            to.join(rest)
                        };
                        if self.win.preview.as_ref() == Some(&old) {
                            self.win.preview = Some(new.clone());
                        }
                        if !self.win.docs[tab].follow_move(&new) && !self.win.docs[tab].is_dirty() {
                            let _ = self.take_tab(tab);
                            self.open_path(new, Place::Tab, ctx);
                        }
                    }
                    _ => {}
                }
            }
        }
        self.switch_to(front.min(self.windows.len() - 1));
    }

    /// Into the preview tab, taking the place of the file it showed.
    fn put_in_preview(&mut self, doc: Box<dyn DocumentView>, path: PathBuf) {
        match self.preview_tab() {
            Some(at) => {
                self.win.docs[at] = doc;
                self.set_active(Some(at));
            }
            None => self.replace_blank_or_push(doc),
        }
        self.win.preview = Some(path);
    }

    /// The blank tab a new window starts with gives way to the first real file.
    fn replace_blank_or_push(&mut self, doc: Box<dyn DocumentView>) {
        if self.win.is_blank() {
            self.win.docs[0] = doc;
            self.set_active(Some(0));
        } else {
            self.win.docs.push(doc);
            self.set_active(Some(self.win.docs.len() - 1));
        }
    }

    fn save_tab(&mut self, index: usize, save_as: bool) -> bool {
        let Some(doc) = self.win.docs.get_mut(index) else {
            return false;
        };
        if !doc.can_save() {
            return false;
        }
        // A file a plugin already keeps the new document in (a workspace's
        // copy): saving onto it is no overwrite, so no dialog asks.
        let kept = if doc.path().is_none() {
            self.plugins
                .iter_mut()
                .filter(|p| p.enabled)
                .find_map(|p| p.plugin.save_path(doc.as_mut()))
        } else {
            None
        };
        let target = if !save_as && kept.is_some() {
            kept
        } else if save_as || doc.path().is_none() {
            let mut dialog = with_filters(rfd::FileDialog::new(), &save_filters(&doc.file_types()));
            // Start where the file is, or where a plugin keeps the new one.
            if let Some(dir) = doc.path().or(kept.as_deref()).and_then(Path::parent) {
                dialog = dialog.set_directory(dir);
            }
            if let Some(name) = doc.suggested_file_name() {
                dialog = dialog.set_file_name(name);
            }
            match dialog.save_file() {
                Some(path) => Some(path),
                None => return false,
            }
        } else {
            None
        };
        match doc.save(target.as_deref()) {
            Ok(()) => {
                if let Some(path) = doc.path().map(Path::to_path_buf) {
                    self.settings.remember_recent(&path);
                }
                self.actions.emit(Event::Saved);
                true
            }
            Err(e) => {
                self.actions.error(format!("Could not save: {e}"));
                false
            }
        }
    }

    fn remove_tab(&mut self, index: usize) {
        if index >= self.win.docs.len() {
            return;
        }
        self.win.docs.remove(index);
        let next = match self.win.active {
            _ if self.win.docs.is_empty() => None,
            Some(a) if a > index => Some(a - 1),
            Some(a) => Some(a.min(self.win.docs.len() - 1)),
            None => None,
        };
        self.set_active(next);
        if self.win.docs.is_empty() && !self.quitting && !self.exiting && !self.win.closing {
            // Falls through to the first screen if no kind has a blank page.
            self.new_document();
        }
    }

    fn request_close_tab(&mut self, index: usize) {
        if self.win.docs.get(index).is_some_and(|d| d.is_dirty()) {
            self.win.close_prompt = Some(ClosePrompt {
                tab: index,
                after: AfterClose::Tab,
            });
        } else {
            self.remove_tab(index);
        }
    }

    /// The first unsaved tab, in any window, that no plugin keeps across
    /// the app ending.
    fn first_tab_to_ask_anywhere(&mut self) -> bool {
        self.title_to_ask_anywhere().is_some()
    }

    /// The title of [`Self::first_tab_to_ask_anywhere`]'s tab.
    fn title_to_ask_anywhere(&mut self) -> Option<String> {
        let cur = self.cur;
        for (i, window) in self.windows.iter_mut().enumerate() {
            let docs = if i == cur {
                &mut self.win.docs
            } else {
                &mut window.docs
            };
            if let Some(tab) = first_to_ask(&mut self.plugins, docs) {
                return Some(docs[tab].title());
            }
        }
        None
    }

    /// Every window's files, first window first.
    fn open_tab_paths(&self) -> Vec<PathBuf> {
        (0..self.windows.len())
            .flat_map(|i| self.window(i).docs.iter())
            .filter_map(|d| d.path().map(Path::to_path_buf))
            .collect()
    }

    fn persist(&mut self) {
        if self.exiting {
            // Every window's tabs at once: a plugin that tidies up what it
            // kept must see all of them, not one window's.
            self.with_all_docs(|plugins, docs, _| {
                for loaded in plugins.iter_mut().filter(|p| p.enabled) {
                    loaded.plugin.on_shutdown(docs);
                }
            });
            // A launch from now on waits for this one to end and starts on
            // its own, rather than handing its files to a closing app.
            self.requests = None;
        }
        self.settings.open_tabs = match &self.tabs_at_close {
            Some(tabs) => tabs.clone(),
            None => self.open_tab_paths(),
        };
        for loaded in &self.plugins {
            let info = loaded.plugin.info();
            if let Some(state) = loaded.plugin.save_state() {
                self.settings
                    .plugin_state
                    .insert(info.id.to_string(), state);
            }
            if !info.required {
                if loaded.enabled == info.default_enabled {
                    self.settings.plugin_enabled.remove(info.id);
                } else {
                    self.settings
                        .plugin_enabled
                        .insert(info.id.to_string(), loaded.enabled);
                }
            }
        }
        if let Err(e) = self.settings.save(&self.settings_path) {
            self.actions.error(format!("Could not save settings: {e}"));
        }
    }

    // ---- commands -------------------------------------------------------

    /// Run a command by id, as if chosen from the palette.
    pub fn run_command(&mut self, id: &str, ctx: &egui::Context) {
        // Whatever a command changed shows now, not on the next mouse move:
        // a menu click's frame has already drawn the document.
        ctx.request_repaint();
        // The command sees the options of the window it ran in, and what it
        // sets there stays there.
        let window = self.win.id;
        self.actions.set_window(self.win.flags.clone());
        self.dispatch_command(id, ctx);
        if self.win.id == window {
            self.win.flags = self.actions.window().clone();
        }
    }

    fn dispatch_command(&mut self, id: &str, ctx: &egui::Context) {
        match id {
            "shell.new" => self.new_document(),
            "shell.open" => {
                let mut dialog = with_filters(rfd::FileDialog::new(), &self.open_filters());
                if let Some(dir) = self.open_dialog_dir() {
                    dialog = dialog.set_directory(dir);
                }
                if let Some(paths) = dialog.pick_files() {
                    for path in paths {
                        self.open_path(path, Place::Tab, ctx);
                    }
                }
            }
            "shell.save" => {
                if let Some(a) = self.win.active {
                    self.save_tab(a, false);
                }
            }
            "shell.save_as" => {
                if let Some(a) = self.win.active {
                    self.save_tab(a, true);
                }
            }
            "shell.reload" => {
                if let Some(a) = self.win.active {
                    self.reload_tab(a);
                }
            }
            "shell.close_tab" => {
                if let Some(a) = self.win.active {
                    self.request_close_tab(a);
                }
            }
            "shell.next_tab" => self.step_tab(1),
            "shell.prev_tab" => self.step_tab(-1),
            "shell.palette" => {
                self.win.palette_open = !self.win.palette_open;
                self.win.palette_cursor = 0;
            }
            "shell.settings" => self.win.settings_open = true,
            "shell.toggle_panel" => self.toggle_panel(),
            "shell.toggle_sidebar" => self.win.sidebar_hidden = !self.win.sidebar_hidden,
            "shell.about" => self.win.about_open = true,
            "shell.show_whitespace" => {
                self.settings.show_whitespace = !self.settings.show_whitespace;
            }
            "shell.show_line_endings" => {
                self.settings.show_line_endings = !self.settings.show_line_endings;
            }
            "shell.show_control_chars" => {
                self.settings.show_control_chars = !self.settings.show_control_chars;
            }
            "shell.show_invalid_bytes" => {
                self.settings.show_invalid_bytes = !self.settings.show_invalid_bytes;
            }
            "shell.theme.system" => self.settings.theme = ThemeChoice::System,
            "shell.theme.dark" => self.settings.theme = ThemeChoice::Dark,
            "shell.theme.light" => self.settings.theme = ThemeChoice::Light,
            _ => {
                let owner = self
                    .commands
                    .iter()
                    .position(|c| c.id == id)
                    .and_then(|at| self.command_owner[at]);
                if let Some(index) = owner {
                    self.with_plugin(index, |plugin, cx| plugin.run_command(id, cx));
                }
            }
        }
    }

    fn reload_tab(&mut self, index: usize) {
        if let Some(doc) = self.win.docs.get_mut(index) {
            match doc.reload() {
                Ok(()) => self.actions.emit(Event::Edited),
                Err(e) => self.actions.error(e),
            }
        }
    }

    fn step_tab(&mut self, delta: i32) {
        let len = self.win.docs.len() as i32;
        if len == 0 {
            return;
        }
        let current = self.win.active.unwrap_or(0) as i32;
        self.set_active(Some((current + delta).rem_euclid(len) as usize));
    }

    /// The panels on offer for the active document, in plugin order.
    fn panel_ids(&mut self) -> Vec<&'static str> {
        let mut ids = Vec::new();
        for loaded in &self.plugins {
            if !loaded.enabled || loaded.plugin.panel_title().is_none() {
                continue;
            }
            let doc = self.win.active.and_then(|a| self.win.docs.get_mut(a));
            let mut cx = Cx::new(&mut self.actions, doc);
            if loaded.plugin.panel_applies(&mut cx) {
                ids.push(loaded.plugin.info().id);
            }
        }
        ids
    }

    fn toggle_panel(&mut self) {
        self.win.panel = match self.win.panel {
            Some(_) => None,
            None => self.panel_ids().first().copied(),
        };
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if self.win.close_prompt.is_some() {
            return;
        }
        // More modifiers first, so Ctrl+Shift+S is not taken by Ctrl+S.
        let mut chords: Vec<(Shortcut, usize)> = self
            .commands
            .iter()
            .enumerate()
            .filter(|(at, _)| self.command_visible[*at])
            .filter_map(|(at, c)| c.shortcut.map(|s| (s, at)))
            .collect();
        chords.sort_by_key(|(s, _)| {
            std::cmp::Reverse(
                u8::from(s.modifiers.shift)
                    + u8::from(s.modifiers.alt)
                    + u8::from(s.modifiers.command),
            )
        });
        let mut fired = None;
        ctx.input_mut(|i| {
            for (chord, at) in &chords {
                if i.consume_key(chord.modifiers, chord.key) {
                    fired = Some(*at);
                    break;
                }
            }
        });
        if let Some(at) = fired {
            let id = self.commands[at].id.clone();
            // The palette owns the keyboard, except for the chord that closes it.
            if !self.win.palette_open || id == "shell.palette" {
                self.run_command(&id, ctx);
            }
        }
    }

    fn apply_actions(&mut self, ctx: &egui::Context) {
        // Handling an action can queue more; a bound keeps a plugin loop from
        // hanging the frame.
        for _ in 0..8 {
            let actions = self.actions.drain();
            if actions.is_empty() {
                return;
            }
            for action in actions {
                match action {
                    Action::Notify(level, message) => {
                        self.win.notice = Some(Notice {
                            level,
                            message,
                            at: Instant::now(),
                        });
                    }
                    Action::Emit(event) => self.emit(event),
                    Action::ShowPanel(id) => self.win.panel = Some(id),
                    Action::HidePanel => {
                        self.win.panel = None;
                        self.win.focus_document = true;
                    }
                    Action::FocusDocument => self.win.focus_document = true,
                    Action::OpenPath(path) => self.open_path(path, Place::Tab, ctx),
                    Action::OpenPathPreview(path) => self.open_path(path, Place::Preview, ctx),
                    Action::OpenPathInNewWindow(path) => {
                        self.open_path(path, Place::NewWindow, ctx);
                    }
                    Action::Renamed { from, to } => {
                        self.file_changes.push(FileChange::Renamed { from, to });
                    }
                    Action::Deleted(path) => self.file_changes.push(FileChange::Deleted(path)),
                    Action::OpenPathAs { path, kind } => self.open_path_as(path, kind, ctx),
                    Action::OpenText { title, text } => {
                        let doc = (0..self.providers.len())
                            .filter(|&i| self.provider_on(i))
                            .find_map(|i| self.providers[i].new_with_text(&title, &text));
                        if let Some(doc) = doc {
                            self.win.docs.push(doc);
                            self.set_active(Some(self.win.docs.len() - 1));
                        }
                    }
                    Action::RunCommand(id) => self.run_command(&id, ctx),
                    Action::Quit => self.start_quit(),
                    Action::AddDocument(doc) => {
                        // A blank first page gives way, as it does for a file.
                        let blank = self.win.is_blank();
                        if blank {
                            self.win.docs.clear();
                        }
                        self.win.docs.push(doc);
                        if self.win.active.is_none() || blank {
                            self.set_active(Some(self.win.docs.len() - 1));
                        }
                    }
                }
            }
        }
    }

    // ---- menus ----------------------------------------------------------

    fn show_menu_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let mut run: Option<String> = None;
        egui::menu::bar(ui, |ui| {
            let tree = std::mem::take(&mut self.menu_tree);
            // Plugins may add to Help; it stays one menu, last, with the
            // shell's own entries at its foot.
            let mut help = None;
            for node in &tree.children {
                if node.name == HELP_MENU {
                    help = Some(node);
                    continue;
                }
                if !self.node_has_visible(node) {
                    continue;
                }
                let name = node.name.clone();
                ui.menu_button(name, |ui| {
                    self.show_menu_contents(ui, node, &mut run);
                });
            }
            ui.menu_button(HELP_MENU, |ui| {
                if let Some(node) = help.filter(|node| self.node_has_visible(node)) {
                    self.show_menu_contents(ui, node, &mut run);
                    ui.separator();
                }
                if ui
                    .add(egui::Button::new("Commands…").shortcut_text("Ctrl+Shift+P"))
                    .clicked()
                {
                    run = Some("shell.palette".to_string());
                    ui.close_menu();
                }
                if ui.button("About").clicked() {
                    run = Some("shell.about".to_string());
                    ui.close_menu();
                }
            });
            self.menu_tree = tree;
        });
        if let Some(id) = run {
            self.run_command(&id, ctx);
        }
    }

    /// Whether a command can run now, and whether it is on (for one that
    /// turns something on and off), as its menu entry and button show it.
    fn command_state(&self, index: usize) -> (bool, Option<bool>) {
        let spec = &self.commands[index];
        let active = self.win.active.and_then(|a| self.win.docs.get(a));
        let enabled = match spec.id.as_str() {
            "shell.save" | "shell.save_as" => active.is_some_and(|d| d.can_save()),
            "shell.reload" | "shell.close_tab" => active.is_some(),
            _ => self.command_ready[index],
        };
        let checked = match spec.id.as_str() {
            "shell.show_whitespace" => Some(self.settings.show_whitespace),
            "shell.show_line_endings" => Some(self.settings.show_line_endings),
            "shell.show_control_chars" => Some(self.settings.show_control_chars),
            "shell.show_invalid_bytes" => Some(self.settings.show_invalid_bytes),
            _ => self.command_owner[index].and_then(|owner| {
                self.plugins[owner]
                    .plugin
                    .is_checked(&spec.id, &self.win.flags)
            }),
        };
        (enabled, checked)
    }

    fn toolbar_candidates(&self) -> Vec<usize> {
        self.toolbar_order.clone()
    }

    /// Whether a command's button is on the toolbar.
    pub fn is_on_toolbar(&self, id: &str) -> bool {
        let Some(spec) = self.commands.iter().find(|c| c.id == id) else {
            return false;
        };
        self.settings
            .toolbar
            .get(id)
            .copied()
            .unwrap_or(spec.on_toolbar)
    }

    /// Show or hide a command's button. Kept on disk at once.
    pub fn set_on_toolbar(&mut self, id: &str, shown: bool) {
        let default = self
            .commands
            .iter()
            .find(|c| c.id == id)
            .is_some_and(|c| c.on_toolbar);
        if shown == default {
            self.settings.toolbar.remove(id);
        } else {
            self.settings.toolbar.insert(id.to_string(), shown);
        }
        self.write_settings();
    }

    /// The toolbar's buttons, in order, as (command id, can run now).
    /// What is not on offer for this tab shows greyed out rather than
    /// going away, so the buttons stay where the hand expects them.
    pub fn toolbar_buttons(&self) -> Vec<(String, bool)> {
        if !self.settings.show_toolbar {
            return Vec::new();
        }
        self.toolbar_items()
            .into_iter()
            .map(|i| {
                let (enabled, _) = self.command_state(i);
                (
                    self.commands[i].id.clone(),
                    enabled && self.command_visible[i],
                )
            })
            .collect()
    }

    /// The toolbar's commands, in order. Commands that look the same (Wrap
    /// long lines for text and for logs) are one button: the one for the
    /// tab in front.
    fn toolbar_items(&self) -> Vec<usize> {
        let mut items: Vec<usize> = Vec::new();
        for index in self.toolbar_candidates() {
            if !self.is_on_toolbar(&self.commands[index].id) {
                continue;
            }
            match items.iter().position(|&i| self.same_button(i, index)) {
                Some(at) => {
                    if !self.command_visible[items[at]] && self.command_visible[index] {
                        items[at] = index;
                    }
                }
                None => items.push(index),
            }
        }
        items
    }

    /// Two commands shown as one button: same title and same icon.
    fn same_button(&self, a: usize, b: usize) -> bool {
        let (a, b) = (&self.commands[a], &self.commands[b]);
        a.title == b.title && a.icon == b.icon
    }

    fn write_settings(&mut self) {
        if let Err(e) = self.settings.save(&self.settings_path) {
            self.actions.error(format!("Could not save settings: {e}"));
        }
    }

    fn show_toolbar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let mut run = None;
        let mut last_menu: Option<&str> = None;
        let items = self.toolbar_items();
        let p = Palette::for_ui(ui);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            // Flat until the pointer is on one; then the theme's hover and
            // press colours say it will act, and is acting.
            let widgets = &mut ui.visuals_mut().widgets;
            widgets.inactive.weak_bg_fill = egui::Color32::TRANSPARENT;
            widgets.inactive.bg_stroke = egui::Stroke::NONE;
            for index in items {
                let spec = &self.commands[index];
                let top = spec.menu.and_then(|m| m.split('/').next());
                if last_menu.is_some() && last_menu != top {
                    ui.add_space(4.0);
                    ui.separator();
                    ui.add_space(4.0);
                }
                last_menu = top;
                let (enabled, checked) = self.command_state(index);
                let enabled = enabled && self.command_visible[index];
                let face = match spec.icon {
                    Some(icon) => egui::RichText::new(icon).size(17.0),
                    None => egui::RichText::new(spec.title.trim_end_matches('…')),
                };
                let on = checked == Some(true);
                let button = egui::Button::new(face)
                    .selected(on)
                    .frame(true)
                    .min_size(egui::vec2(28.0, 26.0));
                let mut tip = spec.title.clone();
                if let Some(hint) = spec.shortcut_hint {
                    tip = format!("{tip}  ({hint})");
                } else if let Some(chord) = spec.shortcut {
                    tip = format!("{tip}  ({})", chord_text(ui.ctx(), chord));
                }
                let response = ui
                    .add_enabled(enabled, button)
                    .on_hover_text(&tip)
                    .on_disabled_hover_text(&tip);
                // A button that is on keeps its colour; hovering and pressing
                // still show on top of it.
                if on && response.hovered() {
                    ui.painter().rect_stroke(
                        response.rect,
                        egui::CornerRadius::same(3),
                        egui::Stroke::new(1.0_f32, p.accent),
                        egui::StrokeKind::Inside,
                    );
                }
                if on && response.is_pointer_button_down_on() {
                    ui.painter().rect_filled(
                        response.rect,
                        egui::CornerRadius::same(3),
                        p.accent.gamma_multiply(0.25),
                    );
                }
                if response.clicked() {
                    run = Some(spec.id.clone());
                }
            }
        });
        if let Some(id) = run {
            self.run_command(&id, ctx);
        }
    }

    /// View ▸ Toolbar: the toolbar itself, and each command's button, by
    /// menu. Check boxes, so several can be changed without reopening.
    fn show_toolbar_menu(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        if ui
            .checkbox(&mut self.settings.show_toolbar, "Show toolbar")
            .changed()
        {
            changed = true;
        }
        ui.separator();
        let mut toggles: Vec<(String, bool)> = Vec::new();
        let candidates = self.toolbar_candidates();
        let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
        for index in candidates {
            let top = self.commands[index]
                .menu
                .and_then(|m| m.split('/').next())
                .unwrap_or("");
            match groups.last_mut() {
                Some((name, list)) if *name == top => list.push(index),
                _ => groups.push((top, vec![index])),
            }
        }
        for (name, list) in groups {
            ui.menu_button(name, |ui| {
                for (n, &index) in list.iter().enumerate() {
                    // One entry for commands that are one button.
                    if list[..n].iter().any(|&j| self.same_button(j, index)) {
                        continue;
                    }
                    let spec = &self.commands[index];
                    let mut shown = self.is_on_toolbar(&spec.id);
                    let label = match spec.icon {
                        Some(icon) => format!("{icon}  {}", spec.title),
                        None => spec.title.clone(),
                    };
                    if ui.checkbox(&mut shown, label).changed() {
                        toggles.push((spec.id.clone(), shown));
                    }
                }
            });
        }
        for (id, shown) in toggles {
            let Some(index) = self.commands.iter().position(|c| c.id == id) else {
                continue;
            };
            let alike: Vec<String> = self
                .toolbar_candidates()
                .into_iter()
                .filter(|&j| self.same_button(j, index))
                .map(|j| self.commands[j].id.clone())
                .collect();
            for id in alike {
                self.set_on_toolbar(&id, shown);
            }
        }
        if changed {
            self.write_settings();
        }
    }

    /// A menu with nothing to offer for this document does not show.
    fn node_has_visible(&self, node: &MenuNode) -> bool {
        node.commands.iter().any(|&i| self.command_visible[i])
            || node.children.iter().any(|c| self.node_has_visible(c))
    }

    fn show_menu_contents(&mut self, ui: &mut egui::Ui, node: &MenuNode, run: &mut Option<String>) {
        for &index in &node.commands {
            if !self.command_visible[index] {
                continue;
            }
            let spec = self.commands[index].clone();
            let (enabled, checked) = self.command_state(index);
            let title = match checked {
                Some(true) => format!("✓ {}", spec.title),
                _ => spec.title.clone(),
            };
            let mut button = egui::Button::new(title);
            if let Some(hint) = spec.shortcut_hint {
                button = button.shortcut_text(hint);
            } else if let Some(chord) = spec.shortcut {
                button = button.shortcut_text(chord_text(ui.ctx(), chord));
            }
            if ui.add_enabled(enabled, button).clicked() {
                *run = Some(spec.id.clone());
                ui.close_menu();
            }
        }
        if node.name == "File" {
            let recent = self.settings.recent_files.clone();
            ui.menu_button("Open recent", |ui| {
                if recent.is_empty() {
                    ui.add_enabled(false, egui::Button::new("No recent files"));
                }
                for path in recent {
                    let label = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.to_string_lossy().to_string());
                    // One line each, however long the name: wrapped entries
                    // make a list nobody can scan.
                    let button = egui::Button::new(theme::shorten_middle(&label, 48))
                        .wrap_mode(egui::TextWrapMode::Extend);
                    if ui
                        .add(button)
                        .on_hover_text(path.to_string_lossy())
                        .clicked()
                    {
                        self.actions.push(Action::OpenPath(path));
                        ui.close_menu();
                    }
                }
            });
        }
        if node.name == "View" {
            ui.menu_button("Toolbar", |ui| self.show_toolbar_menu(ui));
            // ⚠ A submenu, not a combo box: pressing on a combo box's list lands
            // outside the menu, which closes it before the click completes.
            ui.menu_button("Theme", |ui| {
                for choice in ThemeChoice::ALL {
                    if ui
                        .radio_value(&mut self.settings.theme, choice, choice.label())
                        .clicked()
                    {
                        ui.close_menu();
                    }
                }
            });
        }
        for child in &node.children {
            if !self.node_has_visible(child) {
                continue;
            }
            ui.menu_button(child.name.clone(), |ui| {
                self.show_menu_contents(ui, child, run);
            });
        }
    }

    #[expect(clippy::too_many_lines, reason = "legacy")]
    fn show_tabs(&mut self, ui: &mut egui::Ui) {
        let p = Palette::for_ui(ui);
        let mut switch = None;
        let mut close = None;
        let mut pin = None;
        let mut new_tab = false;
        let preview = self.preview_tab();
        let mut drag_start = None;
        let mut rects = Vec::with_capacity(self.win.docs.len());
        let bar = ui.max_rect();
        let dragging = self.win.drag.as_ref().map(|d| d.tab);
        let can_create = (0..self.providers.len())
            .any(|i| self.provider_on(i) && self.providers[i].can_create());
        // A tab that came to the front (opened, switched to, or left in
        // front by a close) scrolls into view, so it is never active out of
        // sight. A file that starts loading shows its place the same way.
        let reveal_key = (self.win.active, self.win.docs.len(), self.win.pending.len());
        let reveal = self.win.revealed != Some(reveal_key);
        let new_pending = self
            .win
            .revealed
            .is_none_or(|(_, _, pending)| self.win.pending.len() > pending);
        self.win.revealed = Some(reveal_key);
        egui::ScrollArea::horizontal()
            .id_salt("tabs_scroll")
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    for (i, doc) in self.win.docs.iter().enumerate() {
                        let active = self.win.active == Some(i);
                        let title = doc.title();
                        let full = if doc.is_dirty() {
                            format!("● {title}")
                        } else {
                            title.clone()
                        };
                        let color = if active || dragging == Some(i) {
                            p.ink
                        } else {
                            p.ink_dim
                        };
                        let font = egui::TextStyle::Small.resolve(ui.style());
                        let measure = |s: &str| {
                            ui.fonts(|f| {
                                f.layout_no_wrap(s.to_string(), font.clone(), color)
                                    .size()
                                    .x
                            })
                        };
                        let name = theme::fit_width(&full, TAB_MAX_WIDTH - 2.0 * TAB_PAD, measure);
                        let cut = name != full;
                        // A cut name fills the cap exactly, so long tabs line up.
                        let width = if cut {
                            TAB_MAX_WIDTH
                        } else {
                            (measure(&name) + 2.0 * TAB_PAD)
                                .ceil()
                                .clamp(TAB_MIN_WIDTH, TAB_MAX_WIDTH)
                        };
                        // Dragged by its name: along the row to reorder, out
                        // of the window to split it off.
                        let (rect, tab) = ui.allocate_exact_size(
                            egui::vec2(width, ui.spacing().interact_size.y),
                            egui::Sense::click_and_drag(),
                        );
                        tab.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &title)
                        });
                        if tab.hovered() {
                            ui.painter().rect_filled(
                                rect,
                                4.0,
                                ui.visuals().widgets.hovered.weak_bg_fill,
                            );
                        }
                        // The preview tab's name leans, as in VS Code.
                        let mut job = egui::text::LayoutJob::single_section(
                            name,
                            egui::TextFormat {
                                font_id: font,
                                color,
                                italics: preview == Some(i),
                                ..Default::default()
                            },
                        );
                        job.wrap.max_rows = 1;
                        let galley = ui.fonts(|f| f.layout_job(job));
                        let at = egui::pos2(
                            rect.left() + TAB_PAD,
                            rect.center().y - galley.size().y / 2.0,
                        );
                        ui.painter().galley(at, galley, color);
                        // The whole name, where the tab could not show it.
                        let tab = match doc.path() {
                            Some(path) => tab.on_hover_text(path.to_string_lossy()),
                            None if cut => tab.on_hover_text(title),
                            None => tab,
                        };
                        if tab.clicked() {
                            switch = Some(i);
                        }
                        if tab.double_clicked() {
                            pin = Some(i);
                        }
                        if tab.middle_clicked() {
                            close = Some(i);
                        }
                        if tab.drag_started_by(egui::PointerButton::Primary) {
                            drag_start = Some(i);
                        }
                        let x = ui
                            .add(
                                egui::Button::new(RichText::new("✕").small().color(p.ink_dim))
                                    .frame(false),
                            )
                            .on_hover_text("Close tab (Ctrl+W)");
                        if x.clicked() {
                            close = Some(i);
                        }
                        let whole = tab.rect.union(x.rect);
                        if dragging == Some(i) {
                            ui.painter().rect_stroke(
                                whole.expand(2.0),
                                4.0,
                                egui::Stroke::new(1.5_f32, p.accent),
                                egui::StrokeKind::Outside,
                            );
                        }
                        if active {
                            ui.painter().hline(
                                whole.x_range(),
                                ui.max_rect().bottom() + 1.0,
                                egui::Stroke::new(2.0_f32, p.accent),
                            );
                            if reveal && !(new_pending && !self.win.pending.is_empty()) {
                                // A little room beside it, so the next tab
                                // shows it is there.
                                ui.scroll_to_rect(whole.expand2(egui::vec2(24.0, 0.0)), None);
                            }
                        }
                        rects.push(whole);
                        ui.add_space(8.0);
                    }
                    let last_pending = self.win.pending.len().checked_sub(1);
                    for (n, pending) in self.win.pending.iter().enumerate() {
                        let name = pending
                            .path
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default();
                        let font = egui::TextStyle::Small.resolve(ui.style());
                        let name = theme::fit_width(&name, TAB_MAX_WIDTH - 2.0 * TAB_PAD, |s| {
                            ui.fonts(|f| {
                                f.layout_no_wrap(s.to_string(), font.clone(), p.ink_dim)
                                    .size()
                                    .x
                            })
                        });
                        let label = ui.label(RichText::new(name).small().color(p.ink_dim));
                        let spinner = ui.spinner();
                        if reveal && new_pending && Some(n) == last_pending {
                            ui.scroll_to_rect(
                                label
                                    .rect
                                    .union(spinner.rect)
                                    .expand2(egui::vec2(24.0, 0.0)),
                                None,
                            );
                        }
                        ui.add_space(8.0);
                    }
                    if can_create
                        && ui
                            .add(
                                egui::Button::new(RichText::new("+").color(p.ink_dim)).frame(false),
                            )
                            .on_hover_text("New (Ctrl+N)")
                            .clicked()
                    {
                        new_tab = true;
                    }
                });
            });
        self.win.tab_bar = bar;
        self.win.tab_rects = rects;
        if let Some(tab) = drag_start {
            self.win.drag = Some(TabDrag {
                tab,
                last_pos: None,
            });
            switch = Some(tab);
        }
        if let Some(i) = switch {
            self.set_active(Some(i));
        }
        // A double click keeps the preview tab, as in VS Code.
        if pin.is_some() && pin == preview {
            self.win.preview = None;
        }
        if new_tab {
            self.new_document();
        }
        if let Some(i) = close {
            self.request_close_tab(i);
        }
        self.follow_tab_drag(ui.ctx());
    }

    /// While a tab is dragged: show what letting go would do. Once let go:
    /// do it.
    fn follow_tab_drag(&mut self, ctx: &egui::Context) {
        let Some(drag) = self.win.drag.as_mut() else {
            return;
        };
        let (pos, down) = ctx.input(|i| (i.pointer.latest_pos(), i.pointer.primary_down()));
        if pos.is_some() {
            drag.last_pos = pos;
        }
        let (tab, at) = (drag.tab, drag.last_pos);
        if tab >= self.win.docs.len() {
            self.win.drag = None;
            return;
        }
        let Some(at) = at else {
            if !down {
                self.win.drag = None;
            }
            return;
        };
        let outcome = self.outcome_at(ctx.screen_rect(), at);
        if down {
            self.show_drag_feedback(ctx, tab, at, &outcome);
            return;
        }
        self.win.drag = None;
        self.drop_target = None;
        self.drag_label = None;
        let from = self.win.id;
        match outcome {
            DropOutcome::Reorder { gap } => self.reorder_tab(tab, gap),
            DropOutcome::StayInside | DropOutcome::OnlyTab => {}
            DropOutcome::ToWindow { window, gap } => self.tab_moves.push(TabMove::ToWindow {
                from,
                tab,
                to: self.windows[window].id,
                at: gap,
            }),
            DropOutcome::Split { pos, size } => self.tab_moves.push(TabMove::Split {
                from,
                tab,
                pos: Some(pos),
                size: Some(size),
            }),
        }
    }

    /// What letting go at `at` (this window's points) would do.
    fn outcome_at(&self, screen: egui::Rect, at: egui::Pos2) -> DropOutcome {
        let others: Vec<(usize, &ShellWindow)> = (0..self.windows.len())
            .filter(|&i| i != self.cur)
            .map(|i| (i, &self.windows[i]))
            .collect();
        drop_outcome(&self.win, &others, self.last_used, screen, at)
    }

    fn show_drag_feedback(
        &mut self,
        ctx: &egui::Context,
        tab: usize,
        at: egui::Pos2,
        outcome: &DropOutcome,
    ) {
        let p = Palette::current(ctx);
        let title = self.win.docs[tab].title();
        ctx.set_cursor_icon(match outcome {
            DropOutcome::StayInside | DropOutcome::OnlyTab => egui::CursorIcon::NoDrop,
            _ => egui::CursorIcon::Grabbing,
        });
        self.drop_target = match outcome {
            DropOutcome::ToWindow { window, gap } => Some(DropTarget {
                window: self.windows[*window].id,
                gap: *gap,
                title: title.clone(),
            }),
            _ => None,
        };
        // Outside this window it cannot draw: a small window of its own
        // follows the pointer there and says what letting go would do.
        let on_screen = self.win.inner_rect.map(|r| r.min + at.to_vec2());
        let label_kind = match outcome {
            DropOutcome::Split { .. } => Some(LabelKind::NewWindow),
            DropOutcome::ToWindow { .. } => Some(LabelKind::AddToWindow),
            DropOutcome::OnlyTab => Some(LabelKind::Nothing),
            DropOutcome::Reorder { .. } | DropOutcome::StayInside => None,
        };
        self.drag_label = match (label_kind, on_screen) {
            (Some(kind), Some(on_screen)) => Some(DragLabel {
                pos: on_screen + egui::vec2(18.0, 18.0),
                outcome: kind,
                title: title.clone(),
            }),
            _ => None,
        };

        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("tab_drag_feedback"),
        ));
        match outcome {
            DropOutcome::Reorder { gap } => {
                // The row lights up, and a bar marks the gap it drops into.
                painter.rect_filled(self.win.tab_bar, 0.0, theme::with_alpha(p.accent, 28));
                if let Some(x) = gap_x(&self.win.tab_rects, *gap) {
                    paint_gap_marker(&painter, x, self.win.tab_bar.y_range(), p.accent);
                }
            }
            DropOutcome::StayInside => {
                // Says where letting go would do something.
                pointer_note(
                    ctx,
                    self.win.id,
                    at,
                    "Nothing happens here",
                    "Drop on the tab row to move it, or outside this window to open it in a new one",
                    p.ink_dim,
                );
            }
            // Outside: the label window and the target window show it.
            _ => {}
        }
    }

    /// The window a tab would land in: lit up, with the gap marked.
    fn show_drop_target(&self, ctx: &egui::Context) {
        let Some(target) = &self.drop_target else {
            return;
        };
        if target.window != self.win.id {
            return;
        }
        let p = Palette::current(ctx);
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("tab_drop_target"),
        ));
        let screen = ctx.screen_rect();
        painter.rect_filled(screen, 0.0, theme::with_alpha(p.accent, 18));
        painter.rect_stroke(
            screen.shrink(2.0),
            4.0,
            egui::Stroke::new(3.0_f32, p.accent),
            egui::StrokeKind::Inside,
        );
        painter.rect_filled(self.win.tab_bar, 0.0, theme::with_alpha(p.accent, 40));
        if let Some(x) = gap_x(&self.win.tab_rects, target.gap) {
            paint_gap_marker(&painter, x, self.win.tab_bar.y_range(), p.accent);
        }
        let text = format!(
            "Drop to add “{}” here",
            theme::shorten_middle(&target.title, TAB_NAME_CHARS)
        );
        let font = egui::FontId::proportional(18.0);
        let galley = painter.layout_no_wrap(text, font, p.on_accent);
        let pill =
            egui::Rect::from_center_size(screen.center(), galley.size() + egui::vec2(36.0, 20.0));
        painter.rect_filled(pill, 8.0, p.accent);
        painter.galley(pill.center() - galley.size() / 2.0, galley, p.on_accent);
    }

    fn show_status_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom(egui::Id::new("status_bar").with(self.win.id)).show(
            ctx,
            |ui| {
                let p = Palette::for_ui(ui);
                let expired = self.win.notice.as_ref().is_some_and(|n| {
                    n.level == NoticeLevel::Info && n.at.elapsed() > Duration::from_secs(5)
                });
                if expired {
                    self.win.notice = None;
                }
                ui.horizontal(|ui| {
                    if let Some(a) = self.win.active
                        && let Some(doc) = self.win.docs.get_mut(a)
                    {
                        doc.status(ui, &mut self.actions);
                    }
                    if let Some(notice) = &self.win.notice {
                        let (icon, color) = match notice.level {
                            NoticeLevel::Error => ("⚠", p.error),
                            NoticeLevel::Info => ("ℹ", p.accent),
                        };
                        ui.separator();
                        ui.colored_label(color, format!("{icon} {}", notice.message));
                        if ui.small_button("✕").on_hover_text("Dismiss").clicked() {
                            self.win.notice = None;
                        }
                    }
                    let mut texts = Vec::new();
                    for i in 0..self.plugins.len() {
                        if self.plugins[i].enabled {
                            let doc = self.win.active.and_then(|a| self.win.docs.get_mut(a));
                            let mut cx = Cx::new(&mut self.actions, doc);
                            if let Some(text) = self.plugins[i].plugin.status_text(&mut cx) {
                                texts.push((text, self.plugins[i].plugin.status_busy()));
                            }
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        for (text, busy) in texts {
                            ui.label(text);
                            // Right to left: the spinner sits before the text.
                            if busy {
                                ui.spinner();
                            }
                            ui.separator();
                        }
                    });
                });
            },
        );
    }

    /// The sidebar plugin on offer: the first that has one to show now.
    fn sidebar_plugin(&self) -> Option<usize> {
        self.plugins
            .iter()
            .position(|p| p.enabled && p.plugin.sidebar_title().is_some())
    }

    /// The column on the left, beside every tab (VS Code's Explorer).
    fn show_sidebar(&mut self, ctx: &egui::Context) {
        if self.win.sidebar_hidden {
            return;
        }
        let Some(index) = self.sidebar_plugin() else {
            return;
        };
        let title = self.plugins[index]
            .plugin
            .sidebar_title()
            .unwrap_or_default();
        egui::SidePanel::left(egui::Id::new("plugin_sidebar").with(self.win.id))
            .default_width(240.0)
            .min_width(140.0)
            .show(ctx, |ui| {
                let mut close = false;
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        close = ui
                            .add(egui::Button::new("✕").frame(false))
                            .on_hover_text("Close sidebar (Ctrl+Shift+E)")
                            .clicked();
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            theme::section_label(ui, &title);
                        });
                    });
                });
                ui.separator();
                if close {
                    self.win.sidebar_hidden = true;
                    self.win.focus_document = true;
                    return;
                }
                egui::ScrollArea::vertical()
                    .id_salt("plugin_sidebar_scroll")
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        self.with_plugin(index, |plugin, cx| plugin.show_sidebar(ui, cx));
                    });
            });
    }

    #[expect(clippy::excessive_nesting, reason = "legacy")]
    fn show_side_panel(&mut self, ctx: &egui::Context) {
        let Some(id) = self.win.panel else { return };
        // Off, or not for the active document (the last tab may just have closed).
        let ids = self.panel_ids();
        let index = self.plugins.iter().position(|p| p.plugin.info().id == id);
        let Some(index) = index.filter(|_| ids.contains(&id)) else {
            self.win.panel = None;
            return;
        };
        egui::SidePanel::right(egui::Id::new("plugin_panel").with(self.win.id))
            .default_width(320.0)
            .min_width(240.0)
            .show(ctx, |ui| {
                let mut close = false;
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        close = ui
                            .add(egui::Button::new("✕").frame(false))
                            .on_hover_text("Close panel (Ctrl+\\)")
                            .clicked();
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            for other in &ids {
                                let title = self
                                    .plugins
                                    .iter()
                                    .find(|p| p.plugin.info().id == *other)
                                    .and_then(|p| p.plugin.panel_title().map(str::to_string))
                                    .unwrap_or_default();
                                if ids.len() == 1 {
                                    theme::section_label(ui, &title);
                                } else if ui.selectable_label(*other == id, title).clicked() {
                                    self.win.panel = Some(other);
                                }
                            }
                        });
                    });
                });
                ui.separator();
                if close {
                    self.win.panel = None;
                    self.win.focus_document = true;
                    return;
                }
                egui::ScrollArea::vertical()
                    .id_salt("plugin_panel_scroll")
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        self.with_plugin(index, |plugin, cx| plugin.show_panel(ui, cx));
                    });
            });
    }

    #[expect(clippy::too_many_lines, reason = "legacy")]
    fn show_settings(&mut self, ctx: &egui::Context) {
        if !self.win.settings_open {
            return;
        }
        let mut open = true;
        let mut toggled: Vec<(usize, bool)> = Vec::new();
        egui::Window::new("Settings")
            .id(egui::Id::new("settings_window"))
            .collapsible(false)
            .resizable(false)
            .default_width(460.0)
            .pivot(egui::Align2::CENTER_TOP)
            .default_pos(ctx.screen_rect().center_top() + egui::vec2(0.0, 72.0))
            .open(&mut open)
            .show(ctx, |ui| {
                // Plugins add to this, so it can outgrow any window.
                let tallest = (ctx.screen_rect().height() - 150.0).max(160.0);
                egui::ScrollArea::vertical()
                    .id_salt("settings_scroll")
                    .max_height(tallest)
                    .show(ui, |ui| {
                        egui::Grid::new("settings_grid")
                            .num_columns(2)
                            .spacing([18.0, 9.0])
                            .show(ui, |ui| {
                                ui.label("Theme");
                                ui.horizontal(|ui| {
                                    for choice in ThemeChoice::ALL {
                                        ui.selectable_value(
                                            &mut self.settings.theme,
                                            choice,
                                            choice.label(),
                                        );
                                    }
                                });
                                ui.end_row();
                                ui.label("Font");
                                egui::ComboBox::from_id_salt("font_choice")
                                    .selected_text(self.settings.font.label())
                                    .show_ui(ui, |ui| {
                                        for font in settings::FontSetting::ALL {
                                            ui.selectable_value(
                                                &mut self.settings.font,
                                                font,
                                                font.label(),
                                            );
                                        }
                                    });
                                ui.end_row();
                                ui.label("Font size");
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::DragValue::new(&mut self.settings.font_size)
                                            .speed(0.5)
                                            .range(
                                                settings::MIN_FONT_SIZE..=settings::MAX_FONT_SIZE,
                                            ),
                                    );
                                    if ui.button("Reset").clicked() {
                                        self.settings.font_size = settings::DEFAULT_FONT_SIZE;
                                    }
                                });
                                ui.end_row();
                                ui.label("Show");
                                ui.vertical(|ui| {
                                    ui.checkbox(&mut self.settings.show_whitespace, "Whitespace");
                                    ui.checkbox(
                                        &mut self.settings.show_line_endings,
                                        "Line endings",
                                    );
                                    ui.checkbox(
                                        &mut self.settings.show_control_chars,
                                        "Control characters",
                                    );
                                    ui.checkbox(
                                        &mut self.settings.show_invalid_bytes,
                                        "Invalid bytes",
                                    );
                                });
                                ui.end_row();
                                ui.label("On launch");
                                ui.checkbox(&mut self.settings.reopen_tabs, "Reopen the last tabs");
                                ui.end_row();
                            });
                        for i in 0..self.plugins.len() {
                            if !self.plugins[i].enabled || !self.plugins[i].plugin.has_settings() {
                                continue;
                            }
                            ui.add_space(10.0);
                            theme::section_label(ui, self.plugins[i].plugin.info().name);
                            ui.add_space(2.0);
                            self.with_plugin(i, |plugin, cx| plugin.show_settings(ui, cx));
                        }
                        let optional = self.plugins.iter().any(|p| !p.plugin.info().required);
                        if !optional {
                            return;
                        }
                        ui.add_space(10.0);
                        theme::section_label(ui, "Plugins");
                        ui.add_space(2.0);
                        let dim = Palette::for_ui(ui).ink_dim;
                        for (i, loaded) in self.plugins.iter().enumerate() {
                            let info = loaded.plugin.info();
                            if info.required {
                                continue;
                            }
                            let mut on = loaded.enabled;
                            if ui.checkbox(&mut on, info.name).changed() {
                                toggled.push((i, on));
                            }
                            ui.indent(info.id, |ui| {
                                ui.colored_label(dim, RichText::new(info.description).small());
                            });
                        }
                    });
            });
        self.win.settings_open = open;
        // A change here reaches documents drawn earlier in this frame only on
        // the next one; ask for it rather than wait for the mouse to move.
        if ctx.input(|i| !i.events.is_empty()) {
            ctx.request_repaint();
        }
        for (index, on) in toggled {
            self.set_plugin_enabled(index, on);
        }
    }

    fn set_plugin_enabled(&mut self, index: usize, on: bool) {
        self.plugins[index].enabled = on;
        if on {
            self.with_plugin(index, |plugin, cx| plugin.on_enable(cx));
            if let Some(dark) = self.last_dark {
                let display = self.settings.display();
                self.with_plugin(index, |plugin, cx| {
                    plugin.on_event(Event::ThemeChanged { dark }, cx);
                    plugin.on_event(Event::DisplayChanged(display), cx);
                    plugin.on_event(Event::ActiveDocumentChanged, cx);
                });
            }
        } else {
            if self.win.panel == Some(self.plugins[index].plugin.info().id) {
                self.win.panel = None;
            }
            self.with_plugin(index, |plugin, cx| plugin.on_disable(cx));
        }
        self.rebuild_commands();
    }

    #[expect(clippy::too_many_lines, reason = "legacy")]
    fn show_palette(&mut self, ctx: &egui::Context) {
        if !self.win.palette_open {
            return;
        }
        let matches: Vec<usize> = filter_commands(&self.commands, &self.win.palette_query)
            .into_iter()
            .filter(|&at| self.command_visible[at])
            .collect();
        let (down, up) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
            )
        });
        let cursor = step_cursor(self.win.palette_cursor, matches.len(), down, up);
        self.win.palette_cursor = cursor;
        let enter = ctx.input(|i| i.key_pressed(egui::Key::Enter));
        let close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let p = Palette::current(ctx);
        let mut chosen: Option<String> = None;
        let mut changed = false;
        let shown = egui::Window::new("Command palette")
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .min_width(480.0)
            .max_width(480.0)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 64.0])
            .show(ctx, |ui| {
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.win.palette_query)
                        .hint_text("Type a command")
                        .desired_width(f32::INFINITY),
                );
                resp.request_focus();
                changed = resp.changed();
                ui.add_space(6.0);
                egui::ScrollArea::vertical()
                    .max_height(380.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let height = ui.spacing().interact_size.y;
                        for (row, &index) in matches.iter().enumerate() {
                            let spec = &self.commands[index];
                            let (rect, resp) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), height),
                                egui::Sense::click(),
                            );
                            let selected = row == cursor;
                            if selected {
                                ui.painter().rect_filled(rect, 3.0, p.accent);
                            } else if resp.hovered() {
                                ui.painter().rect_filled(rect, 3.0, p.raised);
                            }
                            let inner = rect.shrink2(egui::vec2(8.0, 0.0));
                            let fg = if selected { p.on_accent } else { p.ink };
                            ui.painter().text(
                                inner.left_center(),
                                egui::Align2::LEFT_CENTER,
                                &spec.title,
                                egui::TextStyle::Body.resolve(ui.style()),
                                fg,
                            );
                            let hint = spec
                                .shortcut_hint
                                .map(str::to_string)
                                .or_else(|| spec.shortcut.map(|s| chord_text(ui.ctx(), s)));
                            if let Some(hint) = hint {
                                ui.painter().text(
                                    inner.right_center(),
                                    egui::Align2::RIGHT_CENTER,
                                    hint,
                                    egui::TextStyle::Monospace.resolve(ui.style()),
                                    if selected { p.on_accent } else { p.ink_dim },
                                );
                            }
                            if selected && (down || up) {
                                resp.scroll_to_me(None);
                            }
                            if resp.clicked() || (selected && enter) {
                                chosen = Some(spec.id.clone());
                            }
                        }
                        if matches.is_empty() {
                            ui.add_space(8.0);
                            ui.colored_label(p.ink_dim, "No matching command");
                        }
                    });
            });
        // A click anywhere else puts it away, as a menu does.
        let clicked_outside = ctx.input(|i| i.pointer.any_pressed())
            && match (shown.as_ref(), ctx.input(|i| i.pointer.interact_pos())) {
                (Some(window), Some(pos)) => !window.response.rect.contains(pos),
                _ => false,
            };
        let close = close || clicked_outside;
        if changed {
            self.win.palette_cursor = 0;
        }
        if chosen.is_some() || close {
            self.win.palette_open = false;
            self.win.palette_query.clear();
            self.win.palette_cursor = 0;
            self.win.focus_document = true;
        }
        if let Some(id) = chosen {
            self.run_command(&id, ctx);
        }
    }

    fn show_close_prompt(&mut self, ctx: &egui::Context) {
        let Some(prompt) = &self.win.close_prompt else {
            return;
        };
        let tab = prompt.tab;
        let name = self
            .win
            .docs
            .get(tab)
            .map(|d| d.title())
            .unwrap_or_default();
        use CloseAnswer as Choice;
        let mut choice = None;
        egui::Window::new("Unsaved changes")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 96.0])
            .show(ctx, |ui| {
                ui.label(format!("Save changes to {name}?"));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add(theme::primary_button(ui, "Save")).clicked() {
                        choice = Some(Choice::Save);
                    }
                    if ui.button("Don't save").clicked() {
                        choice = Some(Choice::Discard);
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Some(Choice::Cancel);
                    }
                });
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    choice = Some(Choice::Cancel);
                }
            });
        let Some(choice) = choice else { return };
        self.answer_close_prompt(choice);
    }

    /// Answer the "Save changes?" question of the window in front, as its
    /// buttons do. Does nothing when it is not asking.
    pub fn answer_close_prompt(&mut self, choice: CloseAnswer) {
        let Some(prompt) = self.win.close_prompt.take() else {
            return;
        };
        let tab = prompt.tab;
        let after = prompt.after;
        let keep_going = match choice {
            CloseAnswer::Cancel => false,
            // Save As was cancelled or the write failed: keep the tab.
            CloseAnswer::Save => self.save_tab(tab, false),
            CloseAnswer::Discard => true,
        };
        if !keep_going {
            self.quitting = false;
            self.tabs_at_close = None;
            self.win.closing = false;
            return;
        }
        match after {
            AfterClose::Tab => self.remove_tab(tab),
            AfterClose::Window => {
                self.remove_tab(tab);
                self.continue_close_window();
            }
            // The next prompt, or the end, comes at the start of the next frame.
            AfterClose::Quit => self.remove_tab(tab),
        }
    }

    /// What shows with no tab open: what can be done, and nothing else.
    #[expect(clippy::too_many_lines, reason = "legacy")]
    fn show_first_screen(&mut self, ui: &mut egui::Ui) -> Option<&'static str> {
        let p = Palette::for_ui(ui);
        let body = ui.style().text_styles[&egui::TextStyle::Body].size;
        let mut command = None;
        let mut open = None;
        ui.add_space((ui.available_height() * 0.22).max(24.0));
        ui.vertical_centered(|ui| {
            ui.set_max_width(ui.available_width().min(520.0));
            let display = egui::FontFamily::Name(theme::DISPLAY_FAMILY.into());
            if let Some(pending) = self.win.pending.first() {
                let name = pending
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                ui.label(
                    RichText::new(format!("Opening {name}"))
                        .family(display)
                        .size(body * 1.8)
                        .color(p.ink),
                );
                ui.add_space(14.0);
                ui.spinner();
                return;
            }
            ui.label(
                RichText::new("Drop a file here")
                    .family(display)
                    .size(body * 2.2)
                    .color(p.ink),
            );
            ui.add_space(14.0);
            if ui
                .add(theme::primary_button(ui, "Open file…"))
                .on_hover_text("Ctrl+O")
                .clicked()
            {
                command = Some("shell.open");
            }
            if self.settings.recent_files.is_empty() {
                return;
            }
            ui.add_space(30.0);
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                theme::section_label(ui, "Recent");
            });
            ui.add_space(2.0);
            for path in &self.settings.recent_files {
                let (rect, resp) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), ui.spacing().interact_size.y),
                    egui::Sense::click(),
                );
                if resp.hovered() {
                    ui.painter().rect_filled(rect, 3.0, p.raised);
                }
                let inner = rect.shrink2(egui::vec2(8.0, 0.0));
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.to_string_lossy().to_string());
                ui.painter().text(
                    inner.left_center(),
                    egui::Align2::LEFT_CENTER,
                    name,
                    egui::TextStyle::Body.resolve(ui.style()),
                    p.ink,
                );
                let parent = path
                    .parent()
                    .map(|d| d.to_string_lossy().to_string())
                    .unwrap_or_default();
                ui.painter().text(
                    inner.right_center(),
                    egui::Align2::RIGHT_CENTER,
                    theme::shorten_middle(&parent, 44),
                    egui::TextStyle::Small.resolve(ui.style()),
                    p.ink_dim,
                );
                if resp.on_hover_text(path.to_string_lossy()).clicked() {
                    open = Some(path.clone());
                }
            }
        });
        if let Some(path) = open {
            self.actions.push(Action::OpenPath(path));
        }
        command
    }

    fn show_about(&mut self, ctx: &egui::Context) {
        if !self.win.about_open {
            return;
        }
        let mut open = true;
        egui::Window::new(format!("About {}", self.app_name))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(format!("Version {}", self.version));
                ui.add_space(6.0);
                theme::section_label(ui, "Plugins");
                for loaded in &self.plugins {
                    let mark = if loaded.enabled { "●" } else { "○" };
                    ui.label(format!("{mark} {}", loaded.plugin.info().name));
                }
            });
        self.win.about_open = open;
    }

    fn sync_look(&mut self, ctx: &egui::Context) {
        if self.applied_font != Some(self.settings.font) {
            desk_ui::fonts::install(ctx, self.settings.font.choice());
            self.applied_font = Some(self.settings.font);
        }
        let look = (self.settings.font_size, self.settings.theme);
        if self.applied_look != Some(look) {
            theme::apply(ctx, look.0, look.1.preference());
            self.applied_look = Some(look);
        }
        let dark = ctx.style().visuals.dark_mode;
        if self.last_dark != Some(dark) {
            self.last_dark = Some(dark);
            self.emit(Event::ThemeChanged { dark });
            self.emit(Event::ActiveDocumentChanged);
        }
        let display = self.settings.display();
        if self.applied_display != Some(display) {
            self.applied_display = Some(display);
            self.emit(Event::DisplayChanged(display));
        }
        self.save_choices(ctx);
    }

    /// ⚠ Not left for closing time: an app that Windows ends at sign-out, or
    /// that is killed, never gets there, and the next launch would come back
    /// without what was turned on.
    fn save_choices(&mut self, ctx: &egui::Context) {
        let choices = self.settings.choices();
        // A font size being dragged changes every frame: write once it settles.
        if choices == self.saved_choices || ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        self.saved_choices = choices;
        if let Err(e) = self.settings.save(&self.settings_path) {
            self.actions.error(format!("Could not save settings: {e}"));
        }
    }

    fn sync_title(&mut self, ctx: &egui::Context) {
        let title = match self.win.active.and_then(|a| self.win.docs.get(a)) {
            Some(doc) => format!(
                "{}{} - {}",
                if doc.is_dirty() { "● " } else { "" },
                doc.title(),
                self.app_name
            ),
            None => self.app_name.to_string(),
        };
        if title != self.win.last_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.win.last_title = title;
        }
    }
}

impl eframe::App for ShellApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.frame(ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if !self.exiting {
            self.exiting = true;
            self.persist();
        }
    }
}

impl ShellApp {
    /// One frame of the whole app: every window. `ctx` is the first window's.
    pub fn frame(&mut self, ctx: &egui::Context) {
        self.sync_look(ctx);
        for tab_move in std::mem::take(&mut self.tab_moves) {
            self.apply_tab_move(tab_move);
        }
        for doc in std::mem::take(&mut self.new_windows) {
            self.open_window_with(doc, None, None);
        }
        for change in std::mem::take(&mut self.file_changes) {
            self.apply_file_change(change, ctx);
        }
        self.retire_windows(Some(ctx));

        // What is about the app rather than one window happens in the window
        // in front: a notice it raises shows there.
        self.switch_to_front();
        self.take_requests(ctx);
        // Disk checks and the like: a tab is cheap to ask once a second.
        if self.last_tick.elapsed() >= Duration::from_secs(1) {
            self.last_tick = Instant::now();
            let actions = &mut self.actions;
            let every_doc = self
                .win
                .docs
                .iter_mut()
                .chain(self.windows.iter_mut().flat_map(|w| w.docs.iter_mut()));
            for doc in every_doc {
                doc.tick(actions);
            }
            let asks = self.title_to_ask_anywhere();
            self.actions.set_closing_would_ask(asks);
            let asking = self.is_closing();
            self.actions.set_asking_to_close(asking);
            self.with_all_docs(|plugins, docs, actions| {
                for loaded in plugins.iter_mut().filter(|p| p.enabled) {
                    loaded.plugin.on_documents(docs, actions);
                }
            });
        }
        self.apply_actions(ctx);
        self.continue_quit(ctx);
        if self.exiting {
            return;
        }

        // Nothing being dragged any more: nothing to point at.
        if !(0..self.windows.len()).any(|i| self.window(i).drag.is_some()) {
            self.drop_target = None;
            self.drag_label = None;
        }

        self.switch_to(0);
        self.window_frame(ctx, true);
        // Without a real window system (tests), the other windows are kept
        // going but not drawn: they would land on top of the first.
        let embedded = ctx.embed_viewports();
        for i in 1..self.windows.len() {
            self.switch_to(i);
            if embedded {
                self.window_frame(ctx, false);
                continue;
            }
            let id = self.win.id;
            let builder = self.win.builder.clone().unwrap_or_default();
            ctx.clone()
                .show_viewport_immediate(id, builder, |ctx, _| self.window_frame(ctx, true));
        }
        if !embedded && let Some(label) = self.drag_label.clone() {
            show_drag_label(ctx, &label);
        }
        self.switch_to_front();
    }

    /// One frame of the current window. `draw` false keeps its documents
    /// loading and its queued work going without drawing anything.
    #[expect(clippy::too_many_lines, reason = "legacy")]
    fn window_frame(&mut self, ctx: &egui::Context, draw: bool) {
        // What its documents draw and its commands do follow its options.
        self.actions.set_window(self.win.flags.clone());
        if draw {
            if ctx.input(|i| i.viewport().focused) == Some(true) && self.last_used != self.win.id {
                self.last_used = self.win.id;
                self.emit(Event::ActiveDocumentChanged);
            }
            if std::mem::take(&mut self.win.bring_to_front) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            if let Some((pos, size)) = self.win.move_to.take() {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
            }
            let (inner, outer) = ctx.input(|i| (i.viewport().inner_rect, i.viewport().outer_rect));
            self.win.inner_rect = inner;
            self.win.outer_rect = outer;
            if self.win.id == egui::ViewportId::ROOT
                && let Some(rect) = inner
            {
                self.settings.window_size = (rect.width(), rect.height());
            }
        }

        self.poll_pending();
        self.apply_actions(ctx);
        self.refresh_visible();
        self.settle_preview();
        if draw {
            self.handle_shortcuts(ctx);
            self.apply_actions(ctx);
            self.refresh_visible();

            for path in ctx
                .input(|i| i.raw.dropped_files.clone())
                .into_iter()
                .filter_map(|f| f.path)
            {
                self.open_path(path, Place::Tab, ctx);
            }

            if ctx.input(|i| i.viewport().close_requested()) && !self.on_close_button() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
        }

        for doc in &mut self.win.docs {
            doc.poll(ctx, &mut self.actions);
        }
        if !draw {
            self.apply_actions(ctx);
            return;
        }
        ctx.request_repaint_after(Duration::from_secs(1));

        // Once a frame, in the window in front: a plugin's dialog shows there
        // and not in every window.
        if self.win.id == self.last_used {
            for i in 0..self.plugins.len() {
                if self.plugins[i].enabled {
                    self.with_plugin(i, |plugin, cx| plugin.on_frame(ctx, cx));
                }
            }
        }

        let salt = self.win.id;
        egui::TopBottomPanel::top(egui::Id::new("menu_bar").with(salt))
            .show(ctx, |ui| self.show_menu_bar(ui, ctx));
        if self.settings.show_toolbar {
            egui::TopBottomPanel::top(egui::Id::new("tool_bar").with(salt))
                .show(ctx, |ui| self.show_toolbar(ui, ctx));
        }
        egui::TopBottomPanel::top(egui::Id::new("tab_bar").with(salt))
            .show(ctx, |ui| self.show_tabs(ui));
        self.show_status_bar(ctx);
        self.show_sidebar(ctx);
        self.show_side_panel(ctx);

        let ground = Palette::current(ctx).ground;
        let take_focus = std::mem::take(&mut self.win.focus_document);
        let mut open_command = None;
        self.actions.set_context_items(self.context_items.clone());
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(ground))
            .show(ctx, |ui| match self.win.active {
                Some(a) if a < self.win.docs.len() => {
                    self.win.docs[a].show(ui, take_focus, &mut self.actions);
                }
                _ => {
                    if let Some(id) = self.show_first_screen(ui) {
                        open_command = Some(id);
                    }
                }
            });
        if let Some(id) = open_command {
            self.run_command(id, ctx);
        }

        self.show_settings(ctx);
        self.show_about(ctx);
        self.show_close_prompt(ctx);
        self.show_palette(ctx);
        drop_overlay(ctx);
        self.show_drop_target(ctx);
        self.apply_actions(ctx);
        // What was drawn this frame may have changed what can run (a first
        // edit makes Undo available): draw again rather than leave the
        // buttons stale until the next input.
        if self.refresh_visible() {
            ctx.request_repaint();
        }
        self.sync_title(ctx);
    }
}

/// The commands under a menu node and its submenus, in the order the menus
/// show them.
/// The type every file dialog offers, matching any file.
fn all_files() -> FileType {
    FileType::new("All files", &["*"])
}

/// What the save dialog lists: the document's own types first, so its first one is picked
/// and a name typed without an extension gets it, then all files.
fn save_filters(own: &[FileType]) -> Vec<FileType> {
    let mut filters = own.to_vec();
    filters.push(all_files());
    filters
}

fn with_filters(mut dialog: rfd::FileDialog, filters: &[FileType]) -> rfd::FileDialog {
    for f in filters {
        dialog = dialog.add_filter(f.display_name(), &f.extensions);
    }
    dialog
}

fn collect_menu_commands(node: &MenuNode, out: &mut Vec<usize>) {
    out.extend(node.commands.iter().copied());
    for child in &node.children {
        collect_menu_commands(child, out);
    }
}

/// What letting go at `at` would do: `at` is in `src`'s points, `screen` is
/// `src`'s own area, `others` the other windows with their indexes.
fn drop_outcome(
    src: &ShellWindow,
    others: &[(usize, &ShellWindow)],
    front: egui::ViewportId,
    screen: egui::Rect,
    at: egui::Pos2,
) -> DropOutcome {
    if src.on_tab_bar(at) {
        return DropOutcome::Reorder {
            gap: src.insert_index(at.x),
        };
    }
    if screen.contains(at) {
        return DropOutcome::StayInside;
    }
    let Some(inner) = src.inner_rect else {
        return DropOutcome::StayInside;
    };
    let on_screen = inner.min + at.to_vec2();
    // Over another window: into its tab row, where it is let go if over the
    // row, else at the end. The one in front wins where they overlap.
    let mut under: Vec<&(usize, &ShellWindow)> = others
        .iter()
        .filter(|(_, w)| {
            w.outer_rect
                .or(w.inner_rect)
                .is_some_and(|r| r.contains(on_screen))
        })
        .collect();
    under.sort_by_key(|(_, w)| w.id != front);
    if let Some((window, target)) = under.first() {
        let gap = match target.inner_rect {
            Some(rect) if target.on_tab_bar(on_screen - rect.min.to_vec2()) => {
                target.insert_index(on_screen.x - rect.min.x)
            }
            _ => target.docs.len(),
        };
        return DropOutcome::ToWindow {
            window: *window,
            gap,
        };
    }
    // Over nothing of ours: a window of its own, under the pointer, the way
    // Sakura Editor does it. A window's only tab has nowhere to go.
    if src.docs.len() > 1 {
        DropOutcome::Split {
            pos: on_screen - egui::vec2(60.0, 12.0),
            size: inner.size(),
        }
    } else {
        DropOutcome::OnlyTab
    }
}

/// Where the bar for a gap in a tab row goes.
fn gap_x(tabs: &[egui::Rect], gap: usize) -> Option<f32> {
    match (tabs.get(gap), tabs.last()) {
        (Some(next), _) => Some(next.left() - 3.0),
        (None, Some(last)) => Some(last.right() + 3.0),
        (None, None) => None,
    }
}

/// A thick bar with a cap at each end, so it reads as "here" at a glance.
fn paint_gap_marker(painter: &egui::Painter, x: f32, y: egui::Rangef, color: egui::Color32) {
    painter.vline(x, y, egui::Stroke::new(3.0_f32, color));
    for (tip, dir) in [(y.min, 1.0), (y.max, -1.0)] {
        painter.add(egui::Shape::convex_polygon(
            vec![
                egui::pos2(x - 6.0, tip),
                egui::pos2(x + 6.0, tip),
                egui::pos2(x, tip + 7.0 * dir),
            ],
            color,
            egui::Stroke::NONE,
        ));
    }
}

/// A two-line note next to the pointer, inside a window.
#[expect(clippy::too_many_arguments, reason = "legacy")]
fn pointer_note(
    ctx: &egui::Context,
    window: egui::ViewportId,
    at: egui::Pos2,
    heading: &str,
    detail: &str,
    color: egui::Color32,
) {
    egui::Area::new(egui::Id::new("tab_drag_note").with(window))
        .order(egui::Order::Tooltip)
        .fixed_pos(at + egui::vec2(16.0, 14.0))
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_max_width(320.0);
                ui.label(RichText::new(heading).strong().color(color));
                ui.label(RichText::new(detail).small().color(color));
            });
        });
}

/// The small window that follows the pointer outside the dragged tab's
/// window: what letting go there would do. It takes no clicks and no focus,
/// so the drag stays with the window it started in.
fn show_drag_label(ctx: &egui::Context, label: &DragLabel) {
    let size = egui::vec2(300.0, 54.0);
    let builder = egui::ViewportBuilder::default()
        .with_title("Tab")
        .with_decorations(false)
        .with_resizable(false)
        .with_always_on_top()
        .with_taskbar(false)
        .with_active(false)
        .with_mouse_passthrough(true)
        .with_position(label.pos)
        .with_inner_size(size);
    let label = label.clone();
    ctx.show_viewport_immediate(
        egui::ViewportId::from_hash_of("desk_shell_tab_drag_label"),
        builder,
        move |ctx, _| {
            let p = Palette::current(ctx);
            let (fill, ink, heading) = match label.outcome {
                LabelKind::NewWindow => (p.accent, p.on_accent, "⧉  Opens in a new window"),
                LabelKind::AddToWindow => (p.accent, p.on_accent, "＋  Adds to this window"),
                LabelKind::Nothing => (p.raised, p.ink_dim, "⊘  Nothing happens: its only tab"),
            };
            egui::CentralPanel::default()
                .frame(
                    egui::Frame::NONE
                        .fill(fill)
                        .inner_margin(egui::Margin::symmetric(12, 6)),
                )
                .show(ctx, |ui| {
                    ui.label(RichText::new(heading).strong().color(ink));
                    ui.label(
                        RichText::new(theme::shorten_middle(&label.title, 40))
                            .small()
                            .color(ink),
                    );
                });
        },
    );
}

/// The first unsaved tab no plugin keeps across the app ending.
fn first_to_ask(plugins: &mut [LoadedPlugin], docs: &mut [Box<dyn DocumentView>]) -> Option<usize> {
    docs.iter_mut().position(|doc| {
        doc.is_dirty()
            && !plugins
                .iter_mut()
                .filter(|p| p.enabled)
                .any(|p| p.plugin.keeps_on_exit(doc.as_mut()))
    })
}

/// The gap a tab let go at `x` falls in: before the first tab whose middle
/// is to its right.
fn insert_index(tabs: &[egui::Rect], x: f32) -> usize {
    tabs.iter().take_while(|r| r.center().x < x).count()
}

/// Where the tab at `index` ends up when the tab at `from` moves to `to`.
fn moved_index(index: usize, from: usize, to: usize) -> usize {
    if index == from {
        to
    } else if from < index && index <= to {
        index - 1
    } else if to <= index && index < from {
        index + 1
    } else {
        index
    }
}

/// Shown over the whole window while files are dragged over it.
fn drop_overlay(ctx: &egui::Context) {
    if ctx.input(|i| i.raw.hovered_files.is_empty()) {
        return;
    }
    let p = Palette::current(ctx);
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::new("file_drop_overlay"),
    ));
    let screen = ctx.screen_rect();
    painter.rect_filled(screen, 0.0, theme::with_alpha(p.ground, 225));
    painter.rect_stroke(
        screen.shrink(10.0),
        5.0,
        egui::Stroke::new(2.0_f32, p.accent),
        egui::StrokeKind::Inside,
    );
    painter.text(
        screen.center(),
        egui::Align2::CENTER_CENTER,
        "Drop to open",
        egui::FontId::new(26.0, egui::FontFamily::Name(theme::DISPLAY_FAMILY.into())),
        p.ink,
    );
}

fn shell_commands() -> Vec<CommandSpec> {
    use egui::{Key, Modifiers};
    let ctrl_shift = Modifiers::COMMAND.plus(Modifiers::SHIFT);
    vec![
        CommandSpec::new("shell.new", "New")
            .icon(desk_ui::icons::FILE_PLUS)
            .menu("File")
            .shortcut(Shortcut::ctrl(Key::N)),
        CommandSpec::new("shell.open", "Open…")
            .icon(desk_ui::icons::FOLDER_OPEN)
            .menu("File")
            .shortcut(Shortcut::ctrl(Key::O)),
        CommandSpec::new("shell.save", "Save")
            .icon(desk_ui::icons::FLOPPY_DISK)
            .menu("File")
            .shortcut(Shortcut::ctrl(Key::S)),
        CommandSpec::new("shell.save_as", "Save as…")
            .icon(desk_ui::icons::FLOPPY_DISK_BACK)
            .menu("File")
            .shortcut(Shortcut::new(ctrl_shift, Key::S)),
        CommandSpec::new("shell.reload", "Reload from disk")
            .icon(desk_ui::icons::ARROWS_CLOCKWISE)
            .menu("File")
            .shortcut(Shortcut::plain(Key::F5)),
        CommandSpec::new("shell.close_tab", "Close tab")
            .icon(desk_ui::icons::X)
            .menu("File")
            .shortcut(Shortcut::ctrl(Key::W)),
        CommandSpec::new("shell.next_tab", "Next tab").shortcut(Shortcut::ctrl(Key::Tab)),
        CommandSpec::new("shell.prev_tab", "Previous tab")
            .shortcut(Shortcut::new(ctrl_shift, Key::Tab)),
        CommandSpec::new("shell.palette", "Commands…").shortcut(Shortcut::new(ctrl_shift, Key::P)),
        CommandSpec::new("shell.toggle_panel", "Show or hide side panel")
            .icon(desk_ui::icons::SIDEBAR_SIMPLE)
            .menu("View")
            .shortcut(Shortcut::ctrl(Key::Backslash))
            .hint("Ctrl+\\"),
        CommandSpec::new("shell.toggle_sidebar", "Show or hide sidebar")
            .icon(desk_ui::icons::SIDEBAR)
            .menu("View")
            .shortcut(Shortcut::new(ctrl_shift, Key::E))
            .hint("Ctrl+Shift+E"),
        CommandSpec::new("shell.settings", "Settings…")
            .icon(desk_ui::icons::GEAR)
            .menu("View")
            .shortcut(Shortcut::ctrl(Key::Comma))
            .hint("Ctrl+,"),
        CommandSpec::new("shell.show_whitespace", "Show whitespace")
            .icon(desk_ui::icons::DOT_OUTLINE)
            .on_toolbar()
            .menu("View"),
        CommandSpec::new("shell.show_line_endings", "Show line endings")
            .icon(desk_ui::icons::ARROW_ELBOW_DOWN_LEFT)
            .on_toolbar()
            .menu("View"),
        CommandSpec::new("shell.show_control_chars", "Show control characters")
            .icon(desk_ui::icons::CODE)
            .menu("View"),
        CommandSpec::new("shell.show_invalid_bytes", "Show invalid bytes")
            .icon(desk_ui::icons::WARNING_OCTAGON)
            .menu("View"),
        CommandSpec::new("shell.theme.system", "Theme: System"),
        CommandSpec::new("shell.theme.dark", "Theme: Dark"),
        CommandSpec::new("shell.theme.light", "Theme: Light"),
        CommandSpec::new("shell.about", "About"),
    ]
}

fn chord_text(ctx: &egui::Context, chord: Shortcut) -> String {
    ctx.format_shortcut(&egui::KeyboardShortcut::new(chord.modifiers, chord.key))
}

/// Commands matching `query`: title starts first, then title or id contains.
fn filter_commands(commands: &[CommandSpec], query: &str) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    let mut scored: Vec<(u8, usize)> = commands
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let title = c.title.to_lowercase();
            let score = if q.is_empty() || title.starts_with(&q) {
                0
            } else if title.contains(&q) {
                1
            } else if c.id.to_lowercase().contains(&q) {
                2
            } else {
                return None;
            };
            Some((score, i))
        })
        .collect();
    scored.sort_by_key(|&(score, i)| (score, i));
    scored.into_iter().map(|(_, i)| i).collect()
}

fn step_cursor(cursor: usize, len: usize, down: bool, up: bool) -> usize {
    if len == 0 {
        return 0;
    }
    let cursor = cursor.min(len - 1);
    match (down, up) {
        (true, false) => (cursor + 1) % len,
        (false, true) => (cursor + len - 1) % len,
        _ => cursor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Blank;

    impl DocumentView for Blank {
        fn title(&self) -> String {
            "blank".into()
        }
        fn path(&self) -> Option<&Path> {
            None
        }
        fn show(&mut self, _ui: &mut egui::Ui, _take_focus: bool, _actions: &mut Actions) {}
        fn as_any_mut(&mut self) -> &mut dyn Any {
            self
        }
    }

    /// A window at `at` on the screen, 400 by 300, with `tabs` tabs of 50
    /// points side by side in a row 30 points tall at its top.
    fn window(serial: u64, at: (f32, f32), tabs: usize) -> ShellWindow {
        let mut w = ShellWindow::new(egui::ViewportId::from_hash_of(serial));
        let inner = egui::Rect::from_min_size(egui::pos2(at.0, at.1), egui::vec2(400.0, 300.0));
        w.inner_rect = Some(inner);
        w.outer_rect = Some(inner.expand(4.0));
        w.tab_bar = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(400.0, 30.0));
        for i in 0..tabs {
            w.docs.push(Box::new(Blank));
            w.tab_rects.push(egui::Rect::from_min_size(
                egui::pos2(i as f32 * 50.0, 0.0),
                egui::vec2(50.0, 30.0),
            ));
        }
        w
    }

    fn screen() -> egui::Rect {
        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0))
    }

    #[test]
    fn letting_go_says_the_same_thing_it_showed() {
        let src = window(1, (0.0, 0.0), 3);
        let other = window(2, (1000.0, 0.0), 2);
        let others = [(1, &other)];
        let front = src.id;
        let at = |x, y| drop_outcome(&src, &others, front, screen(), egui::pos2(x, y));

        // On its own row: the gap under the pointer.
        assert_eq!(at(10.0, 10.0), DropOutcome::Reorder { gap: 0 });
        assert_eq!(at(130.0, 10.0), DropOutcome::Reorder { gap: 3 });
        // Inside its window, off the row: nothing.
        assert_eq!(at(200.0, 200.0), DropOutcome::StayInside);
        // Over the other window's row, and over the rest of it.
        assert_eq!(
            at(1060.0, 10.0),
            DropOutcome::ToWindow { window: 1, gap: 1 }
        );
        assert_eq!(
            at(1060.0, 200.0),
            DropOutcome::ToWindow { window: 1, gap: 2 }
        );
        // Over nothing: a window of its own near the pointer, as big as this.
        match at(600.0, 500.0) {
            DropOutcome::Split { pos, size } => {
                assert!((pos - egui::pos2(600.0, 500.0)).length() < 80.0);
                assert_eq!(size, egui::vec2(400.0, 300.0));
            }
            other => panic!("expected a split, got {other:?}"),
        }
    }

    #[test]
    fn a_windows_only_tab_has_nowhere_to_go_but_another_window() {
        let src = window(1, (0.0, 0.0), 1);
        let other = window(2, (1000.0, 0.0), 2);
        let others = [(1, &other)];
        let at = |x, y| drop_outcome(&src, &others, src.id, screen(), egui::pos2(x, y));
        assert_eq!(at(600.0, 500.0), DropOutcome::OnlyTab);
        assert_eq!(
            at(1010.0, 10.0),
            DropOutcome::ToWindow { window: 1, gap: 0 }
        );
    }

    #[test]
    fn the_gap_marker_sits_between_tabs_and_after_the_last() {
        let tabs = window(1, (0.0, 0.0), 2).tab_rects;
        assert_eq!(gap_x(&tabs, 0), Some(-3.0));
        assert_eq!(gap_x(&tabs, 1), Some(47.0));
        assert_eq!(gap_x(&tabs, 2), Some(103.0));
        assert_eq!(gap_x(&[], 0), None);
    }

    #[test]
    fn every_shell_command_id_is_unique() {
        let mut ids: Vec<String> = shell_commands().into_iter().map(|c| c.id).collect();
        let total = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), total);
    }

    #[test]
    fn palette_ranks_title_prefix_above_substring() {
        let cmds = [
            CommandSpec::new("a", "Reopen file"),
            CommandSpec::new("b", "Open file"),
            CommandSpec::new("shell.open_thing", "Something"),
        ];
        assert_eq!(filter_commands(&cmds, "open"), [1, 0, 2]);
        assert_eq!(filter_commands(&cmds, "zzz"), Vec::<usize>::new());
        assert_eq!(filter_commands(&cmds, "").len(), 3);
    }

    #[test]
    fn palette_cursor_wraps_and_survives_a_shrinking_list() {
        assert_eq!(step_cursor(2, 3, true, false), 0);
        assert_eq!(step_cursor(0, 3, false, true), 2);
        assert_eq!(step_cursor(9, 3, false, false), 2);
        assert_eq!(step_cursor(1, 0, true, false), 0);
    }
}
