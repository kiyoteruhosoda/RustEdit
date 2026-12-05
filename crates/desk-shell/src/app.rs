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

mod support;

use support::*;

mod frame;

mod commands;
mod dialogs;
mod documents;
mod menus;
mod panels;
mod tabs;
mod windows;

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

#[cfg(test)]
mod tests;
