use eframe::egui;

use crate::app::{AppState, LogLevel};

pub struct DebugWindow;

impl DebugWindow {
    pub fn new() -> Self {
        Self
    }

    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub fn show_contents(&self, ui: &mut egui::Ui, state: &AppState) {
        ui.collapsing("File State", |ui| {
            if let Some(file) = state.active() {
                let log = &file.domain.log_file;
                egui::Grid::new("file_state_grid")
                    .num_columns(2)
                    .striped(true)
                    .show(ui, |ui| {
                        ui.label("Path:");
                        ui.label(log.path.to_string_lossy().as_ref());
                        ui.end_row();

                        ui.label("Size:");
                        ui.label(format_bytes(log.file_size()));
                        ui.end_row();

                        ui.label("Encoding:");
                        ui.label(log.encoding.label());
                        ui.end_row();

                        ui.label("Line Ending:");
                        ui.label(log.index.line_ending.to_string());
                        ui.end_row();

                        ui.label("Total Lines:");
                        ui.label(format!("{}", log.total_lines()));
                        ui.end_row();

                        ui.label("Open tabs:");
                        ui.label(format!("{}", state.open_files.len()));
                        ui.end_row();
                    });
            } else if !state.pending_opens.is_empty() {
                for p in &state.pending_opens {
                    ui.label(format!(
                        "Indexing {} — {:.0}%",
                        p.path.display(),
                        p.progress * 100.0
                    ));
                }
            } else {
                ui.label("No file open");
            }
        });

        ui.separator();

        ui.collapsing("Search State", |ui| {
            if let Some(file) = state.active() {
                egui::Grid::new("search_state_grid")
                    .num_columns(2)
                    .striped(true)
                    .show(ui, |ui| {
                        ui.label("Status:");
                        ui.label(if file.search_running {
                            "Running"
                        } else if file.search_cancelled {
                            "Cancelled"
                        } else {
                            "Idle"
                        });
                        ui.end_row();

                        ui.label("Matches Found:");
                        ui.label(format!("{}", file.search_matches.len()));
                        ui.end_row();

                        ui.label("Lines Scanned:");
                        ui.label(format!("{}", file.search_scanned));
                        ui.end_row();

                        ui.label("Filter history depth:");
                        ui.label(format!("{}", file.search_history.len()));
                        ui.end_row();
                    });
            }
        });

        ui.separator();

        ui.collapsing("Memory", |ui| {
            egui::Grid::new("mem_grid")
                .num_columns(2)
                .striped(true)
                .show(ui, |ui| {
                    ui.label("mmap:");
                    ui.label("read-only (OS managed)");
                    ui.end_row();

                    if let Some(file) = state.active() {
                        let index_bytes = file.domain.log_file.total_lines() * 16;
                        ui.label("Line Index:");
                        ui.label(format_bytes(index_bytes));
                        ui.end_row();

                        let result_bytes = file.search_matches.len() * 64;
                        ui.label("Search Results:");
                        ui.label(format_bytes(result_bytes as u64));
                        ui.end_row();
                    }
                });
        });

        ui.separator();

        ui.collapsing("Caret / Selected Line", |ui| match state.active() {
            Some(file) => match file.ui.selected_line {
                Some(line_no) => {
                    ui.label(format!("Selected line: {line_no}"));
                    if let Some(entry) = file.domain.log_file.index.get(line_no) {
                        ui.label(format!("Byte offset: {}", entry.byte_offset()));
                        ui.label(format!("Byte length: {}", entry.byte_len));
                    }
                    match file.domain.log_file.read_line_raw(line_no) {
                        Ok(raw) => {
                            let preview_len = raw.len().min(128);
                            ui.label(format!(
                                "Raw bytes preview: {} / {} bytes",
                                preview_len,
                                raw.len()
                            ));
                            ui.monospace(hex_dump(&raw[..preview_len]));
                        }
                        Err(e) => {
                            ui.colored_label(
                                ui.visuals().error_fg_color,
                                format!("Raw read error: {e}"),
                            );
                        }
                    }
                }
                None => {
                    ui.label("No line selected. Click a line in the log.");
                }
            },
            None => {
                ui.label("No file open.");
            }
        });

        ui.separator();

        ui.label("Log (recent):");
        egui::ScrollArea::vertical()
            .id_salt("debug_log_scroll")
            .max_height(200.0)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for entry in state.debug_log.entries() {
                    let p = super::theme::Palette::for_ui(ui);
                    let color = match entry.level {
                        LogLevel::Info => p.ink,
                        LogLevel::Debug => p.accent,
                        LogLevel::Warn => p.warn,
                        LogLevel::Error => p.error,
                    };
                    ui.colored_label(color, format!("[{}] {}", entry.level, entry.message));
                }
            });
    }
}

fn hex_dump(bytes: &[u8]) -> String {
    let mut out = String::new();
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 && i % 16 == 0 {
            out.push('\n');
        }
        out.push_str(&format!("{b:02X} "));
    }
    out
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1_073_741_824 {
        format!("{:.2} GB", bytes as f64 / 1_073_741_824.0)
    } else if bytes >= 1_048_576 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

impl Default for DebugWindow {
    fn default() -> Self {
        Self::new()
    }
}
