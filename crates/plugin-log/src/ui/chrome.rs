//! The bar above a log: which view is showing, and what can be done to the file.

use desk_shell::{Action as ShellAction, Actions};
use eframe::egui;
use egui::{Align, Layout, RichText};

use crate::app::{Action, AppState, ViewMode};
use crate::ui::file_panel::FilePanel;
use crate::ui::theme::{self, Palette};

/// Which view of the file is showing, and what can be done to the file.
pub fn view_bar(
    ui: &mut egui::Ui,
    state: &mut AppState,
    file_panel: &mut FilePanel,
    actions: &mut Actions,
) {
    let p = Palette::for_ui(ui);
    ui.horizontal(|ui| {
        let Some(file) = state.active_mut() else {
            return;
        };
        let result_count = file.search_matches.len() as u64 + file.query_rows.len() as u64;
        let reload_running = file.reload_running;
        let reload_pending = file.reload_pending;
        let follow = file.follow_tail;
        let follow_paused = file.follow_paused;
        let mut mode: ViewMode = file.ui.view.into();

        let results = if result_count > 0 {
            format!("Results {}", theme::format_count(result_count))
        } else {
            "Results".to_string()
        };
        ui.selectable_value(&mut mode, ViewMode::Log, "Log");
        ui.selectable_value(&mut mode, ViewMode::Search, results);
        ui.selectable_value(&mut mode, ViewMode::Table, "Table");
        if mode != state.workspace.view_mode {
            state.dispatch(Action::SwitchViewMode { mode });
        }

        ui.separator();
        if ui
            .button("←")
            .on_hover_text("Back to the previous position")
            .clicked()
        {
            state.dispatch(Action::NavigateBack);
        }
        if ui
            .button("→")
            .on_hover_text("Forward to the next position")
            .clicked()
        {
            state.dispatch(Action::NavigateForward);
        }
        if ui.button("Go to line…").clicked() {
            file_panel.open_jump_dialog();
        }

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .button("Search panel")
                .on_hover_text("Show or hide the search panel (Ctrl+\\)")
                .clicked()
            {
                actions.push(ShellAction::RunCommand("shell.toggle_panel".to_string()));
            }
            ui.separator();
            let follow_label = match (follow, follow_paused) {
                (true, true) => RichText::new("Follow: paused").color(p.warn),
                (true, false) => RichText::new("Following").color(p.ok),
                (false, _) => RichText::new("Follow"),
            };
            if ui
                .selectable_label(follow, follow_label)
                .on_hover_text("Stay at the end as the file grows (Ctrl+T)")
                .clicked()
            {
                state.toggle_follow_tail();
            }
            let reload_label = if reload_pending {
                RichText::new("Reload: file changed").color(p.warn)
            } else {
                RichText::new("Reload")
            };
            if ui
                .add_enabled(!reload_running, egui::Button::new(reload_label))
                .on_hover_text("Read the file again from disk (F5)")
                .clicked()
            {
                state.reload_active();
            }
        });
    });
}
