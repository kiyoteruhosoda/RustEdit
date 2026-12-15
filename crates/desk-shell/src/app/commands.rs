//! Commands: dispatch, shortcuts and the actions plugins ask for.

use super::*;

impl ShellApp {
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

    pub(super) fn dispatch_command(&mut self, id: &str, ctx: &egui::Context) {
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
            "shell.save_all" => save_all(self),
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

    pub(super) fn reload_tab(&mut self, index: usize) {
        if let Some(doc) = self.win.docs.get_mut(index) {
            match doc.reload() {
                Ok(()) => self.actions.emit(Event::Edited),
                Err(e) => self.actions.error(e),
            }
        }
    }

    pub(super) fn step_tab(&mut self, delta: i32) {
        let len = self.win.docs.len() as i32;
        if len == 0 {
            return;
        }
        let current = self.win.active.unwrap_or(0) as i32;
        self.set_active(Some((current + delta).rem_euclid(len) as usize));
    }

    /// The panels on offer for the active document, in plugin order.
    pub(super) fn panel_ids(&mut self) -> Vec<&'static str> {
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

    pub(super) fn toggle_panel(&mut self) {
        self.win.panel = match self.win.panel {
            Some(_) => None,
            None => self.panel_ids().first().copied(),
        };
    }

    pub(super) fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if self.win.close_prompt.is_some() {
            return;
        }
        // Ctrl+wheel steps through the tabs, stopping at either end.
        let steps = wheel_tab_steps(ctx, self.win.id);
        if steps != 0 && !self.win.palette_open && !self.win.docs.is_empty() {
            let last = self.win.docs.len() as i32 - 1;
            let current = self.win.active.unwrap_or(0) as i32;
            let next = (current + steps).clamp(0, last);
            if next != current {
                self.set_active(Some(next as usize));
            }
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
                if consume_chord(i, *chord) {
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

    pub(super) fn apply_actions(&mut self, ctx: &egui::Context) {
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
}

/// Save every changed tab of the window, in tab order. A tab with no file
/// yet asks where, as Save does; cancelling skips only that tab.
fn save_all(app: &mut ShellApp) {
    let saved = (0..app.win.docs.len())
        .filter(|&i| {
            let doc = &app.win.docs[i];
            doc.can_save() && doc.is_dirty() && app.save_tab(i, false)
        })
        .count();
    if saved > 0 {
        let files = if saved == 1 { "file" } else { "files" };
        app.actions.info(format!("Saved {saved} {files}"));
    }
}

/// Tabs to step for Ctrl+wheel this frame in `window`: one a notch, wheel
/// down to the next tab. A touchpad's small movements add up to a notch,
/// kept per window between frames.
/// Take this frame's press of `chord`, if there is one.
fn consume_chord(i: &mut egui::InputState, chord: Shortcut) -> bool {
    if !chord.by_position {
        return i.consume_key(chord.modifiers, chord.key);
    }
    let at = i.events.iter().position(|event| {
        matches!(
            event,
            egui::Event::Key { key, physical_key, pressed: true, modifiers, .. }
                if physical_key.unwrap_or(*key) == chord.key
                    && modifiers.matches_exact(chord.modifiers)
        )
    });
    at.map(|at| i.events.remove(at)).is_some()
}

fn wheel_tab_steps(ctx: &egui::Context, window: egui::ViewportId) -> i32 {
    let line = ctx.options(|o| o.input_options.line_scroll_speed).max(1.0);
    let notches: f32 = ctx.input(|i| i.events.iter().map(|e| wheel_notches(e, line)).sum());
    let id = egui::Id::unique("tab_wheel").with(window);
    if notches == 0.0 {
        // Ctrl let go: the next turn starts afresh.
        if !ctx.input(|i| i.modifiers.command) {
            ctx.data_mut(|d| d.remove_temp::<f32>(id));
        }
        return 0;
    }
    ctx.data_mut(|d| {
        let held = d.get_temp_mut_or_default::<f32>(id);
        *held += notches;
        let steps = held.trunc();
        *held -= steps;
        steps as i32
    })
}

/// Notches of one event for Ctrl+wheel: wheel down counts up.
fn wheel_notches(event: &egui::Event, line: f32) -> f32 {
    let egui::Event::MouseWheel {
        unit,
        delta,
        modifiers,
        ..
    } = event
    else {
        return 0.0;
    };
    if !modifiers.command {
        return 0.0;
    }
    match unit {
        egui::MouseWheelUnit::Line => -delta.y,
        egui::MouseWheelUnit::Point => -delta.y / line,
        egui::MouseWheelUnit::Page => -delta.y.signum(),
    }
}
