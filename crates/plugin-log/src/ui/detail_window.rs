use eframe::egui;
use rust_log_view::render::byte_renderer::render_line;

use crate::app::AppState;

pub struct DetailWindow;

impl DetailWindow {
    /// Renders the "Open Detail" floating window centrally so any panel
    /// (Log View, Search results, Table, …) can populate
    /// `state.detail_window` and have it appear consistently.
    pub fn show(ctx: &egui::Context, state: &mut AppState) {
        let Some((line_no, content)) = state.detail_window.clone() else {
            return;
        };

        let mut open = true;
        egui::Window::new(format!("Line {}", super::theme::format_count(line_no)))
            .open(&mut open)
            .resizable(true)
            .default_size([900.0, 480.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("Copy line").clicked() {
                        ui.ctx().copy_text(content.clone());
                    }
                });
                ui.separator();

                let mut config = state.render_config.clone();
                config.max_line_chars = 0;
                let spans = render_line(&content, &config);
                egui::ScrollArea::both().show(ui, |ui| {
                    let job = super::spans_to_layout_job(&spans, ui.ctx());
                    ui.add(egui::Label::new(job).wrap_mode(egui::TextWrapMode::Wrap));
                });
            });

        if !open {
            state.detail_window = None;
        }
    }
}
