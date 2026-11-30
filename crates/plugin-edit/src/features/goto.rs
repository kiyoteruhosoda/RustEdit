//! Go to a line, in a small dialog.

use desk_shell::{Action, CommandSpec, Cx, Plugin, PluginInfo, Shortcut};
use desk_ui::theme;
use edicore_text::{ByteOffset, LogicalLine, LogicalPos};
use egui::Key;

use crate::document::TextDocument;

/// `"120"` or `"120:8"`, both counted from 1. `None` when it is neither.
pub fn parse_target(input: &str) -> Option<(u32, u32)> {
    let mut parts = input.trim().splitn(2, ':');
    let line: u32 = parts.next()?.trim().parse().ok()?;
    let col: u32 = match parts.next() {
        Some(col) => col.trim().parse().ok()?,
        None => 1,
    };
    (line >= 1 && col >= 1).then_some((line, col))
}

#[derive(Default)]
pub struct GotoPlugin {
    open: bool,
    focus: bool,
    input: String,
    error: Option<String>,
}

impl GotoPlugin {
    pub fn new() -> Self {
        Self::default()
    }

    fn submit(&mut self, cx: &mut Cx<'_>) {
        let Some(doc) = cx.document::<TextDocument>() else {
            return;
        };
        let lines = doc.view().document().line_count();
        match parse_target(&self.input) {
            Some((line, col)) if line <= lines => {
                let pos = LogicalPos {
                    line: LogicalLine(line - 1),
                    byte: ByteOffset(col - 1),
                };
                doc.select(pos, pos);
                self.open = false;
                self.error = None;
                cx.actions.push(Action::FocusDocument);
            }
            _ => {
                self.error = Some(format!(
                    "Enter a line from 1 to {}",
                    theme::format_count(u64::from(lines))
                ));
                self.focus = true;
            }
        }
    }
}

impl Plugin for GotoPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "goto",
            name: "Go to line",
            description: "Ctrl+G jumps to a line number.",
            default_enabled: true,
            required: false,
        }
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![
            CommandSpec::new("goto.open", "Go to line…")
                .icon(desk_ui::icons::HASH)
                .menu("Edit")
                .shortcut(Shortcut::ctrl(Key::G)),
        ]
    }

    fn applies(&self, _id: &str, cx: &mut Cx<'_>) -> bool {
        cx.document::<TextDocument>().is_some()
    }

    fn run_command(&mut self, _id: &str, _cx: &mut Cx<'_>) {
        self.open = true;
        self.focus = true;
        self.error = None;
    }

    fn on_frame(&mut self, ctx: &egui::Context, cx: &mut Cx<'_>) {
        if !self.open {
            return;
        }
        let mut open = true;
        let mut submit = false;
        let mut cancel = false;
        egui::Window::new("Go to line")
            .collapsible(false)
            .resizable(false)
            .default_width(280.0)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 72.0])
            .open(&mut open)
            .show(ctx, |ui| {
                let input = ui.add(
                    egui::TextEdit::singleline(&mut self.input)
                        .hint_text("Line, or line:column")
                        .desired_width(f32::INFINITY),
                );
                if std::mem::take(&mut self.focus) {
                    input.request_focus();
                }
                if input.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    submit = true;
                }
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.add(theme::primary_button(ui, "Go")).clicked() {
                        submit = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
                if ui.input(|i| i.key_pressed(Key::Escape)) {
                    cancel = true;
                }
            });
        self.open = open && !cancel;
        if cancel {
            cx.actions.push(Action::FocusDocument);
        }
        if submit {
            self.submit(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_parse_with_or_without_a_column() {
        assert_eq!(parse_target("120"), Some((120, 1)));
        assert_eq!(parse_target(" 120 : 8 "), Some((120, 8)));
        assert_eq!(parse_target("0"), None);
        assert_eq!(parse_target("abc"), None);
        assert_eq!(parse_target("5:x"), None);
        assert_eq!(parse_target(""), None);
    }
}
