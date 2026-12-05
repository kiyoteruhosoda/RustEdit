//! The result summary, export and the search history.

use super::*;

impl LogSelectionPolicyView {
    /// How the last run went, and the controls for stepping through its hits.
    pub(super) fn show_result_summary(
        &mut self,
        ui: &mut egui::Ui,
        state: &mut AppState,
        p: &Palette,
    ) {
        let Some(f) = state.active() else {
            return;
        };
        let count = |n: usize| theme::format_count(n as u64);
        let mut lines: Vec<(String, Color32)> = Vec::new();
        if f.search_running {
            lines.push((
                format!("{} matches so far…", count(f.search_matches.len())),
                p.ink,
            ));
        } else if !f.search_matches.is_empty() || f.search_scanned > 0 {
            lines.push((
                format!(
                    "{} matches in {} lines{}",
                    count(f.search_matches.len()),
                    theme::format_count(f.search_scanned),
                    if f.search_cancelled {
                        ", cancelled"
                    } else {
                        ""
                    }
                ),
                p.ink,
            ));
            if f.search_truncated {
                lines.push((
                    "⚠ Too many matches to list them all. Narrow the search.".to_string(),
                    p.warn,
                ));
            }
        }
        if let Some(err) = &f.query_error {
            lines.push((format!("DSL error: {err}"), p.error));
        }
        if f.query_running {
            lines.push((format!("{} rows so far…", count(f.query_rows.len())), p.ink));
        } else if let Some(vm) = &f.query_result_view {
            lines.push((
                format!(
                    "{} rows from {} lines in {} ms{}",
                    theme::format_count(vm.row_count as u64),
                    theme::format_count(f.query_scanned),
                    vm.elapsed_ms,
                    if f.query_cancelled { ", cancelled" } else { "" }
                ),
                p.ink,
            ));
        }
        let matches = f.navigation.matches.len();
        let current = f.navigation.cursor.map(|i| i + 1).unwrap_or(0);

        if lines.is_empty() && matches == 0 {
            return;
        }
        ui.add_space(6.0);
        for (text, color) in lines {
            ui.colored_label(color, text);
        }
        if matches > 0 {
            ui.horizontal(|ui| {
                if ui.button("‹ Previous").on_hover_text("Shift+F3").clicked() {
                    state.dispatch(Action::FindPrev);
                }
                if ui.button("Next ›").on_hover_text("F3").clicked() {
                    state.dispatch(Action::FindNext);
                }
                ui.colored_label(
                    p.ink_dim,
                    format!("{} of {}", count(current), count(matches)),
                );
            });
        }
    }

    /// R-4: exports search matches (with optional context) or DSL rows.
    pub(super) fn show_export(
        &mut self,
        ui: &mut egui::Ui,
        state: &mut AppState,
        has_results: bool,
        has_query_rows: bool,
    ) {
        egui::CollapsingHeader::new("Export")
            .id_salt("export_section")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("export_format_combo")
                        .selected_text(self.export_format.label())
                        .show_ui(ui, |ui| {
                            for fmt in [
                                ExportFormat::PlainText,
                                ExportFormat::Csv,
                                ExportFormat::Tsv,
                                ExportFormat::JsonLines,
                                ExportFormat::Project,
                            ] {
                                ui.selectable_value(&mut self.export_format, fmt, fmt.label());
                            }
                        });
                    egui::ComboBox::from_id_salt("export_encoding_combo")
                        .selected_text(self.export_encoding.label())
                        .show_ui(ui, |ui| {
                            for enc in ExportEncoding::all() {
                                ui.selectable_value(&mut self.export_encoding, *enc, enc.label());
                            }
                        });
                });
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(has_results, egui::Button::new("Save matches…"))
                        .on_hover_text("Matches and the lines around them")
                        .clicked()
                    {
                        self.save_results(state);
                    }
                    if ui
                        .add_enabled(has_query_rows, egui::Button::new("Save DSL rows…"))
                        .on_hover_text("The columns the query selects")
                        .clicked()
                    {
                        self.save_dsl_rows(state);
                    }
                });
            });
    }

    /// R-8: re-run a previous search, modifiers and all.
    pub(super) fn show_search_history(&mut self, ui: &mut egui::Ui) {
        if self.search_history.is_empty() {
            return;
        }
        let mut chosen: Option<SearchHistoryEntry> = None;
        let mut clear = false;
        // A menu, not a combo box: it has no current value to show.
        ui.menu_button(format!("History {}", self.search_history.len()), |ui| {
            for entry in &self.search_history {
                if ui.button(entry.label()).clicked() {
                    chosen = Some(entry.clone());
                    ui.close_menu();
                }
            }
            ui.separator();
            if ui.button("Clear history").clicked() {
                clear = true;
                ui.close_menu();
            }
        });
        if let Some(entry) = chosen {
            self.query_text = entry.pattern;
            self.mode = if entry.regex {
                SearchMode::Regex
            } else {
                SearchMode::Contains
            };
            self.case_sensitive = entry.case_sensitive;
            self.whole_word = entry.whole_word;
            self.exclude = entry.exclude;
        }
        if clear {
            self.search_history.clear();
        }
    }

    /// The search that is about to run, in history form.
    pub(super) fn history_entry(&self) -> SearchHistoryEntry {
        SearchHistoryEntry {
            pattern: self.query_text.clone(),
            regex: matches!(self.mode, SearchMode::Regex),
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
            exclude: self.exclude,
        }
    }

    /// Record the search that just started (R-8). Empty patterns and exact
    /// repeats are not appended — the list is for re-running work, not for
    /// logging keystrokes.
    pub(super) fn remember_search(&mut self) {
        let entry = self.history_entry();
        rust_log_view::infra::settings::remember_search_in(&mut self.search_history, entry);
    }
}
