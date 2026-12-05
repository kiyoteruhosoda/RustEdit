use eframe::egui;

use crate::app::AppState;
use crate::ui::theme::{self, Palette};
use rust_log_view::application::{CommandRequest, ReopenWithEncodingCommand};
use rust_log_view::render::byte_renderer::detect_non_printable_tokens;
use rust_log_view::types::FileEncoding;

pub struct StatusBar;

/// What the file is on the left (encoding, line ending, size); where you are
/// in it and what is running on the right. The file name is not repeated
/// here: the tab already says it. The encoding combobox is the single
/// editable control; everything else is read-only display.
impl StatusBar {
    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub fn show(ui: &mut egui::Ui, state: &mut AppState) {
        let mut requested_encoding: Option<FileEncoding> = None;
        let render_config = state.render_config.clone();
        let p = Palette::for_ui(ui);

        {
            // Left section
            match state.active_mut() {
                Some(file) => {
                    let log = &file.domain.log_file;
                    let mut selected = file.ui.selected_encoding;
                    egui::ComboBox::from_id_salt("status_bar_encoding_select")
                        .selected_text(selected.label())
                        .show_ui(ui, |ui| {
                            for enc in FileEncoding::all() {
                                ui.selectable_value(&mut selected, *enc, enc.label());
                            }
                        });
                    if selected != file.ui.selected_encoding {
                        requested_encoding = Some(selected);
                    }
                    ui.separator();
                    ui.label(log.index.line_ending.to_string());
                    ui.separator();
                    ui.label(format_bytes(log.file_size()));
                }
                None => {
                    if !state.pending_opens.is_empty() {
                        ui.label("Indexing…");
                    } else {
                        ui.label("No file open");
                    }
                }
            }

            // Center / right sections — only meaningful when a file is active.
            // We still consult the active borrow for the center, then drop
            // it before doing the right-side spinner so the borrow checker
            // remains happy.
            if let Some(file) = state.active_mut() {
                let total_lines = file.domain.log_file.total_lines();
                let total_match = file.navigation.matches.len();
                let current = file.navigation.cursor.map(|i| i + 1).unwrap_or(0);
                let filter_count = file.applied_filters.len();
                let selected_line = file.ui.selected_line;

                // Recompute the per-line hidden-byte count when either
                // the focused line or the render config changes.
                let signature = render_config.signature();
                if file.hidden_byte_diagnostics.line_no != selected_line
                    || file.hidden_byte_diagnostics.config_signature != signature
                {
                    file.hidden_byte_diagnostics.line_no = selected_line;
                    file.hidden_byte_diagnostics.config_signature = signature;
                    file.hidden_byte_diagnostics.hidden_count = selected_line
                        .and_then(|line_no| file.domain.log_file.read_line(line_no).ok())
                        .map(|content| detect_non_printable_tokens(&content, &render_config).len())
                        .unwrap_or(0);
                }
                let hidden_bytes = file.hidden_byte_diagnostics.hidden_count;

                let follow_tail = file.follow_tail;
                let follow_paused = file.follow_paused;
                let reload_pending = file.reload_pending;
                let reload_running = file.reload_running;
                let reload_progress = file.reload_progress;

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // Right (running indicators)
                    if reload_running {
                        if reload_progress > 0.0 {
                            ui.add(
                                egui::ProgressBar::new(reload_progress)
                                    .desired_width(90.0)
                                    .show_percentage(),
                            );
                        } else {
                            ui.spinner();
                        }
                        ui.label("Re-indexing…");
                        ui.separator();
                    }
                    // R-1: a view that silently lags the file on disk is
                    // worse than no reload feature at all — say so.
                    if reload_pending {
                        ui.colored_label(p.warn, "File changed on disk (F5)");
                        ui.separator();
                    }
                    if follow_tail {
                        let (text, color) = if follow_paused {
                            ("Follow paused", p.warn)
                        } else {
                            ("Following", p.ok)
                        };
                        ui.colored_label(color, text);
                        ui.separator();
                    }
                    if file.search_running {
                        ui.spinner();
                        ui.label(format!(
                            "Searching: {} matches",
                            theme::format_count(file.search_matches.len() as u64)
                        ));
                        ui.separator();
                    }
                    if file.query_running {
                        ui.spinner();
                        ui.label(format!(
                            "Running DSL: {} rows",
                            theme::format_count(file.query_rows.len() as u64)
                        ));
                        ui.separator();
                    }

                    // Center (Ln / match / filter / hidden-bytes)
                    if hidden_bytes > 0 {
                        ui.colored_label(p.warn, format!("⚠ {hidden_bytes} hidden bytes"));
                        ui.separator();
                    }
                    if filter_count > 1 {
                        ui.label(format!("{filter_count} filter stages"));
                        ui.separator();
                    }
                    if total_match > 0 {
                        ui.label(format!(
                            "Match {} of {}",
                            theme::format_count(current as u64),
                            theme::format_count(total_match as u64)
                        ));
                        ui.separator();
                    }
                    let total = theme::format_count(total_lines);
                    ui.label(match selected_line {
                        Some(ln) => format!("Line {} of {total}", theme::format_count(ln)),
                        None => format!("{total} lines"),
                    });
                });
            } else if !state.pending_opens.is_empty() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spinner();
                    ui.label("Indexing…");
                });
            }
        }

        if let Some(encoding) = requested_encoding {
            let _ = state.dispatch_command(CommandRequest::ReopenWithEncoding(
                ReopenWithEncodingCommand {
                    selected_encoding: encoding,
                },
            ));
        }
    }
}

/// Human-readable byte size with binary units (KiB / MiB / GiB).
fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = KIB * 1024;
    const GIB: u64 = MIB * 1024;
    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_bytes_uses_binary_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1.0 KiB");
        assert_eq!(format_bytes(1024 * 1024), "1.0 MiB");
        assert_eq!(format_bytes(1024 * 1024 * 1024), "1.0 GiB");
    }
}
