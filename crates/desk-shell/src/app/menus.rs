//! The menu bar and the toolbar.

use super::*;
use crate::flight;

impl ShellApp {
    // ---- menus ----------------------------------------------------------

    pub(super) fn show_menu_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let mut run: Option<String> = None;
        egui::MenuBar::new().ui(ui, |ui| {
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
                    ui.close();
                }
                if ui.button("About").clicked() {
                    run = Some("shell.about".to_string());
                    ui.close();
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
    pub(super) fn command_state(&self, index: usize) -> (bool, Option<bool>) {
        let spec = &self.commands[index];
        let active = self.win.active.and_then(|a| self.win.docs.get(a));
        let enabled = match spec.id.as_str() {
            "shell.save" | "shell.save_as" => active.is_some_and(|d| d.can_save()),
            "shell.save_all" => self.win.docs.iter().any(|d| d.can_save() && d.is_dirty()),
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

    pub(super) fn toolbar_candidates(&self) -> Vec<usize> {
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
    pub(super) fn toolbar_items(&self) -> Vec<usize> {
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
    pub(super) fn same_button(&self, a: usize, b: usize) -> bool {
        let (a, b) = (&self.commands[a], &self.commands[b]);
        a.title == b.title && a.icon == b.icon
    }

    pub(super) fn write_settings(&mut self) {
        if let Err(e) = self.settings.save(&self.settings_path) {
            self.actions.error(format!("Could not save settings: {e}"));
        }
    }

    pub(super) fn show_toolbar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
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
                let flying = spec.icon.zip(flight::progress(ui.ctx(), &spec.id));
                let face = match spec.icon {
                    // The button keeps its size while its icon is on its way.
                    Some(icon) if flying.is_some() => egui::RichText::new(icon)
                        .size(17.0)
                        .color(egui::Color32::TRANSPARENT),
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
                if let Some((icon, t)) = flying {
                    flight::paint(ui, response.rect, icon, t);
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
    pub(super) fn show_toolbar_menu(&mut self, ui: &mut egui::Ui) {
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
    pub(super) fn node_has_visible(&self, node: &MenuNode) -> bool {
        node.commands.iter().any(|&i| self.command_visible[i])
            || node.children.iter().any(|c| self.node_has_visible(c))
    }

    pub(super) fn show_menu_contents(
        &mut self,
        ui: &mut egui::Ui,
        node: &MenuNode,
        run: &mut Option<String>,
    ) {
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
                ui.close();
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
                        ui.close();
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
                        ui.close();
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
}
