use eframe::egui;

use rust_log_view::{
    application::{CommandRequest, JumpCommand},
    types::FileEncoding,
};

use crate::app::AppState;
use crate::ui::theme::{self, Palette};

pub struct FilePanel {
    /// Encoding used when opening the *next* file via this panel. Distinct
    /// from `OpenFileUiProjection::selected_encoding`, which describes the
    /// encoding currently in effect for an already-open file.
    pub default_open_encoding: FileEncoding,
    pub jump_dialog: JumpDialogState,
}

impl FilePanel {
    pub fn new() -> Self {
        Self {
            default_open_encoding: FileEncoding::Utf8,
            jump_dialog: JumpDialogState::default(),
        }
    }

    pub fn open_jump_dialog(&mut self) {
        self.jump_dialog.open = true;
        self.jump_dialog.focus_pending = true;
        self.jump_dialog.error_message = None;
    }

    pub fn show_jump_dialog(&mut self, state: &mut AppState, ctx: &egui::Context) {
        if !self.jump_dialog.open {
            return;
        }

        let max_line = state
            .active()
            .map(|f| f.domain.log_file.total_lines())
            .unwrap_or(0);
        let mut should_close = false;
        let mut is_open = self.jump_dialog.open;

        egui::Window::new("Go to line")
            .collapsible(false)
            .resizable(false)
            .default_width(300.0)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 72.0])
            .open(&mut is_open)
            .show(ctx, |ui| {
                let input = ui.add(
                    egui::TextEdit::singleline(&mut self.jump_dialog.line_input)
                        .hint_text(format!("1 – {}", theme::format_count(max_line)))
                        .desired_width(f32::INFINITY),
                );
                if self.jump_dialog.focus_pending {
                    input.request_focus();
                    self.jump_dialog.focus_pending = false;
                }
                let enter_pressed =
                    input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if let Some(err) = &self.jump_dialog.error_message {
                    ui.colored_label(Palette::for_ui(ui).error, err);
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let jump_clicked = ui.add(crate::ui::theme::primary_button(ui, "Go")).clicked();
                    if jump_clicked || enter_pressed {
                        let command = JumpCommand {
                            raw_input: self.jump_dialog.line_input.clone(),
                            max_line,
                        };
                        match state.dispatch_command(CommandRequest::Jump(command)) {
                            Ok(_) => {
                                self.jump_dialog.error_message = None;
                                should_close = true;
                            }
                            Err(e) => {
                                self.jump_dialog.error_message = Some(e.to_string());
                                self.jump_dialog.focus_pending = true;
                            }
                        }
                    }
                    if ui.button("Cancel").clicked() {
                        should_close = true;
                    }
                });
                if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    should_close = true;
                }
            });

        if should_close {
            is_open = false;
        }
        self.jump_dialog.open = is_open;
    }
}

#[derive(Default)]
pub struct JumpDialogState {
    pub open: bool,
    pub line_input: String,
    pub error_message: Option<String>,
    /// Put the caret in the field on the next frame.
    pub focus_pending: bool,
}

impl Default for FilePanel {
    fn default() -> Self {
        Self::new()
    }
}
