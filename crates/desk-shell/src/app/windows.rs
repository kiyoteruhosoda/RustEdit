//! Windows of the shell: listing, moving tabs between them, opening, closing and quitting.

use super::*;

impl ShellApp {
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

    pub(super) fn window(&self, i: usize) -> &ShellWindow {
        if i == self.cur {
            &self.win
        } else {
            &self.windows[i]
        }
    }

    pub(super) fn window_index(&self, id: egui::ViewportId) -> Option<usize> {
        (0..self.windows.len()).find(|&i| self.window(i).id == id)
    }

    /// Run `f` with every window in `windows` (and a stand-in in `win`), then
    /// make the window at the index it returns the current one.
    pub(super) fn with_windows_parked<R>(&mut self, f: impl FnOnce(&mut Self) -> (usize, R)) -> R {
        std::mem::swap(&mut self.win, &mut self.windows[self.cur]);
        let (next, result) = f(self);
        self.cur = next.min(self.windows.len() - 1);
        std::mem::swap(&mut self.win, &mut self.windows[self.cur]);
        result
    }

    pub(super) fn switch_to(&mut self, i: usize) {
        if i != self.cur && i < self.windows.len() {
            self.with_windows_parked(|_| (i, ()));
        }
    }

    pub(super) fn switch_to_front(&mut self) {
        let front = self.front_window();
        self.switch_to(front);
    }

    /// Lend every open document, in every window, as one list: first window
    /// first, each in tab order. For plugin calls that are about all of them.
    pub(super) fn with_all_docs<R>(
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

    pub(super) fn new_window_id(&mut self) -> egui::ViewportId {
        self.window_serial += 1;
        egui::ViewportId::from_hash_of(("desk_shell_window", self.window_serial))
    }

    /// Remove the tab from the current window, without the blank page that
    /// closing the last tab leaves.
    pub(super) fn take_tab(&mut self, index: usize) -> Option<Box<dyn DocumentView>> {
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

    pub(super) fn reorder_tab(&mut self, from: usize, to: usize) {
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

    pub(super) fn apply_tab_move(&mut self, tab_move: TabMove) {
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
    pub(super) fn open_window_with(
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
    pub(super) fn retire_windows(&mut self, ctx: Option<&egui::Context>) {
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
    pub(super) fn take_requests(&mut self, ctx: &egui::Context) {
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
    pub(super) fn on_close_button(&mut self) -> bool {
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
    pub(super) fn begin_close_window(&mut self) {
        if self.quitting || self.win.closing {
            return;
        }
        self.win.closing = true;
        self.continue_close_window();
    }

    pub(super) fn continue_close_window(&mut self) {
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
    pub(super) fn start_quit(&mut self) {
        if self.quitting || self.exiting {
            return;
        }
        self.quitting = true;
        self.tabs_at_close = Some(self.open_tab_paths());
    }

    /// Step through the unsaved tabs of every window one prompt at a time,
    /// then end the app.
    pub(super) fn continue_quit(&mut self, ctx: &egui::Context) {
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

    pub(super) fn with_plugin(
        &mut self,
        index: usize,
        f: impl FnOnce(&mut dyn Plugin, &mut Cx<'_>),
    ) {
        let doc = self.win.active.and_then(|a| self.win.docs.get_mut(a));
        let mut cx = Cx::new(&mut self.actions, doc);
        f(self.plugins[index].plugin.as_mut(), &mut cx);
    }

    pub(super) fn emit(&mut self, event: Event) {
        for i in 0..self.plugins.len() {
            if self.plugins[i].enabled {
                self.with_plugin(i, |plugin, cx| plugin.on_event(event, cx));
            }
        }
    }

    pub(super) fn set_active(&mut self, index: Option<usize>) {
        self.win.active = index;
        self.win.focus_document = true;
        self.emit(Event::ActiveDocumentChanged);
    }
}
