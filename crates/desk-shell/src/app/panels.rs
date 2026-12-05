//! The status bar, the sidebar, side panels and the settings screen.

use super::*;

impl ShellApp {
    pub(super) fn show_status_bar(&mut self, ctx: &egui::Context) {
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
    pub(super) fn sidebar_plugin(&self) -> Option<usize> {
        self.plugins
            .iter()
            .position(|p| p.enabled && p.plugin.sidebar_title().is_some())
    }

    /// The column on the left, beside every tab (VS Code's Explorer).
    pub(super) fn show_sidebar(&mut self, ctx: &egui::Context) {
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
    pub(super) fn show_side_panel(&mut self, ctx: &egui::Context) {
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
    pub(super) fn show_settings(&mut self, ctx: &egui::Context) {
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

    pub(super) fn set_plugin_enabled(&mut self, index: usize, on: bool) {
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
}
