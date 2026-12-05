//! The command palette, the close prompt, the first screen and About.

use super::*;

impl ShellApp {
    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub(super) fn show_palette(&mut self, ctx: &egui::Context) {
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

    pub(super) fn show_close_prompt(&mut self, ctx: &egui::Context) {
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
    pub(super) fn show_first_screen(&mut self, ui: &mut egui::Ui) -> Option<&'static str> {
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

    pub(super) fn show_about(&mut self, ctx: &egui::Context) {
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
}
