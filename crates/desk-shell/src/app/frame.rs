//! Drawing a frame: every window, and one window.

use super::*;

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
    pub(super) fn window_frame(&mut self, ctx: &egui::Context, draw: bool) {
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
