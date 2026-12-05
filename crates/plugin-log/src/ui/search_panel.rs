use eframe::egui;
use egui::Color32;

use rust_log_view::{
    application::{
        ApplyFilterCommand, ClearFilterCommand, CommandPayload, CommandRequest, CompleteDslCommand,
        DslCompletion, ExecuteDslCommand, RebuildSearchContextCommand, SearchQueryCommand,
        UndoFilterCommand, UpdateHighlightCommand,
    },
    domain::log_selection_policy::{LogSelectionInput, LogSelectionMode, policy_for},
    types::{
        ContextConfig, ExportConfig, ExportEncoding, ExportFormat, SearchPattern, SearchQuery,
    },
};

use crate::app::{Action, AppState};
use crate::ui::theme::primary_button;
use crate::ui::theme::{self, Palette};
use rust_log_view::domain::filter_pipeline::{AppliedFilter, FilterStage};
use rust_log_view::infra::settings::{HighlightPatternDto, SearchHistoryEntry};
use rust_log_view::types::MatchOptions;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SearchMode {
    Contains,
    Regex,
    LineRange,
    Dsl,
}
impl SearchMode {
    fn to_domain_mode(self) -> LogSelectionMode {
        match self {
            SearchMode::Contains => LogSelectionMode::Contains,
            SearchMode::Regex => LogSelectionMode::Regex,
            SearchMode::LineRange => LogSelectionMode::LineRange,
            SearchMode::Dsl => LogSelectionMode::Dsl,
        }
    }
}

const DEFAULT_DSL: &str =
    "where raw.contains(\"ERROR\")\n| context before 5 after 5\n| select lineNo, raw\n| limit 1000";

#[expect(clippy::struct_excessive_bools, reason = "legacy")]
pub struct LogSelectionPolicyView {
    pub mode: SearchMode,
    pub query_text: String,
    pub dsl_text: String,
    pub case_sensitive: bool,
    /// Match the pattern only at word boundaries (R-8).
    pub whole_word: bool,
    /// Select the lines that do NOT match (R-8).
    pub exclude: bool,
    /// Previously run searches, newest first (R-8). Persisted with the
    /// settings so the list survives a restart.
    pub search_history: Vec<SearchHistoryEntry>,
    pub before_lines: u64,
    pub after_lines: u64,
    pub line_range_start: String,
    pub line_range_end: String,
    /// If true and existing results exist, the next search filters within them.
    pub filter_within_results: bool,
    /// Export format for the Save button.
    pub export_format: ExportFormat,
    /// Byte encoding of exported files (R-6).
    pub export_encoding: ExportEncoding,
    /// Completion candidates for the DSL editor (R-2).
    dsl_completions: Vec<DslCompletion>,
    /// (text, caret byte) the candidates were computed for — recomputing
    /// every frame would walk the query prefix on each repaint.
    dsl_completion_key: Option<(String, usize)>,
    /// Cached parse diagnostic, keyed by the text it describes. The panel
    /// redraws every frame; re-parsing each time is wasted work.
    dsl_diagnostic: Option<(String, Option<DslDiagnostic>)>,
    /// Put the caret in the mode's input on the next frame (Ctrl+F).
    focus_pending: bool,
}

/// A DSL parse failure, ready to render (R-2).
#[derive(Clone, Debug)]
struct DslDiagnostic {
    message: String,
    line: usize,
    column: usize,
    /// The offending source line with a caret under the column, when the
    /// position points at a real line.
    excerpt: Option<String>,
}

/// Longest filter-stage label before it is shortened; the panel is narrow.
const FILTER_LABEL_CHARS: usize = 30;

/// How many completion chips fit on the panel before it gets noisy.
const MAX_COMPLETION_CHIPS: usize = 8;

impl LogSelectionPolicyView {
    pub fn new() -> Self {
        Self {
            mode: SearchMode::Contains,
            query_text: String::new(),
            dsl_text: DEFAULT_DSL.to_string(),
            case_sensitive: false,
            whole_word: false,
            exclude: false,
            search_history: Vec::new(),
            before_lines: 0,
            after_lines: 0,
            line_range_start: String::new(),
            line_range_end: String::new(),
            filter_within_results: false,
            export_format: ExportFormat::PlainText,
            export_encoding: ExportEncoding::Utf8,
            dsl_completions: Vec::new(),
            dsl_completion_key: None,
            dsl_diagnostic: None,
            focus_pending: false,
        }
    }

    /// Ctrl+F. A line range has nothing to type a search into, so it gives way
    /// to a text search; DSL keeps its own editor.
    pub fn request_focus(&mut self) {
        if self.mode == SearchMode::LineRange {
            self.mode = SearchMode::Contains;
        }
        self.focus_pending = true;
    }

    /// Match modifiers currently selected in the panel (R-8). Only the
    /// textual modes carry them; a line-range or DSL selection is unaffected.
    pub fn match_options(&self) -> MatchOptions {
        match self.mode {
            SearchMode::Contains | SearchMode::Regex => MatchOptions {
                whole_word: self.whole_word,
                invert: self.exclude,
            },
            _ => MatchOptions::default(),
        }
    }

    /// Top to bottom in the order of the task: say what to find, run it, read
    /// how it went and step through the hits. Everything else stays folded.
    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub fn show(&mut self, ui: &mut egui::Ui, state: &mut AppState) {
        let p = Palette::for_ui(ui);
        ui.add_space(4.0);

        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.mode, SearchMode::Contains, "Text");
            ui.selectable_value(&mut self.mode, SearchMode::Regex, "Regex");
            ui.selectable_value(&mut self.mode, SearchMode::LineRange, "Lines");
            ui.selectable_value(&mut self.mode, SearchMode::Dsl, "DSL");
        });
        ui.add_space(4.0);

        let mut run_now = false;
        match self.mode {
            SearchMode::Contains | SearchMode::Regex => {
                let hint = if self.mode == SearchMode::Regex {
                    "Regular expression"
                } else {
                    "Find in file"
                };
                let mut output = egui::TextEdit::singleline(&mut self.query_text)
                    .hint_text(hint)
                    .desired_width(f32::INFINITY)
                    .show(ui);
                let resp = output.response.clone();
                if self.focus_pending {
                    // Ctrl+F: typing replaces the last search, as in any editor.
                    resp.request_focus();
                    let end = egui::text::CCursor::new(self.query_text.chars().count());
                    output
                        .state
                        .cursor
                        .set_char_range(Some(egui::text::CCursorRange::two(
                            egui::text::CCursor::new(0),
                            end,
                        )));
                    output.state.store(ui.ctx(), resp.id);
                    self.focus_pending = false;
                }
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    run_now = true;
                    resp.request_focus();
                }
                ui.horizontal(|ui| {
                    toggle(ui, &mut self.case_sensitive, "Aa", "Match case");
                    toggle(ui, &mut self.whole_word, "Word", "Whole words only");
                    toggle(ui, &mut self.exclude, "NOT", "Lines that do not match");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.show_search_history(ui);
                    });
                });
            }
            SearchMode::LineRange => {
                ui.horizontal(|ui| {
                    ui.label("From");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.line_range_start).desired_width(90.0),
                    );
                    ui.label("to");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.line_range_end).desired_width(90.0),
                    );
                });
            }
            SearchMode::Dsl => {
                let text_height = ui.text_style_height(&egui::TextStyle::Monospace) * 6.0;
                let mut cursor_char: Option<usize> = None;
                let mut editor_focused = false;
                egui::ScrollArea::vertical()
                    .id_salt("dsl_scroll")
                    .max_height(text_height + 8.0)
                    .show(ui, |ui| {
                        let output = egui::TextEdit::multiline(&mut self.dsl_text)
                            .id_salt("dsl_editor")
                            .font(egui::TextStyle::Monospace)
                            .desired_width(f32::INFINITY)
                            .desired_rows(6)
                            .show(ui);
                        if self.focus_pending {
                            output.response.request_focus();
                            self.focus_pending = false;
                        }
                        editor_focused = output.response.has_focus();
                        cursor_char = output.cursor_range.map(|range| range.primary.ccursor.index);
                    });
                self.show_dsl_completions(ui, state, cursor_char, editor_focused);
                self.show_dsl_diagnostics(ui, state);
            }
        }

        if matches!(
            self.mode,
            SearchMode::Contains | SearchMode::Regex | SearchMode::LineRange
        ) {
            ui.horizontal(|ui| {
                ui.label("Show lines around each match:");
                ui.add(
                    egui::DragValue::new(&mut self.before_lines)
                        .range(0..=100_000)
                        .prefix("before "),
                );
                ui.add(
                    egui::DragValue::new(&mut self.after_lines)
                        .range(0..=100_000)
                        .prefix("after "),
                );
            });
        }

        // Sync context window to AppState after the fields are processed so
        // that rebuild_search_context() sees the current frame's values if a
        // rebuild is triggered in the same frame (Undo filter, pipeline
        // reorder/remove).
        state.search_context_config.before = self.before_lines;
        state.search_context_config.after = self.after_lines;

        ui.add_space(4.0);

        let has_results = state
            .active()
            .map(|f| !f.search_matches.is_empty())
            .unwrap_or(false);
        let is_running = state.active_search_running() || state.active_query_running();

        // Enter and Search always cover the whole file: Ctrl+F, a new word and
        // Enter has to find that word, not silently look inside the last
        // result. Narrowing is its own button.
        let can_narrow = has_results && mode_allows_incremental_filtering(self.mode);
        self.filter_within_results = false;

        ui.horizontal(|ui| {
            let can_search = state.active().is_some() && !is_running;
            let label = match self.mode {
                SearchMode::Dsl => "Run",
                _ => "Search",
            };
            if ui
                .add_enabled(can_search, primary_button(ui, label))
                .on_hover_text("Enter")
                .clicked()
            {
                run_now = true;
            }
            if can_narrow
                && !is_running
                && ui
                    .button("Narrow results")
                    .on_hover_text("Search only within the current results")
                    .clicked()
            {
                run_now = true;
                self.filter_within_results = true;
            }
            // Keyed on the stages, not the hits: a stage that narrowed the
            // results to nothing is exactly when these are needed.
            let stages = state.active().map(|f| f.applied_filters.len()).unwrap_or(0);
            if (has_results || stages > 0) && !is_running && ui.button("Clear").clicked() {
                let _ = state.dispatch_command(CommandRequest::ClearFilter(ClearFilterCommand));
            }
            if stages > 1 && !is_running && ui.button("Undo").clicked() {
                let _ = state.dispatch_command(CommandRequest::UndoFilter(UndoFilterCommand));
            }
            if is_running {
                if ui.button("Cancel").clicked()
                    && let Some(f) = state.active()
                {
                    f.cancel_search();
                    f.cancel_query();
                }
                ui.spinner();
            }
        });

        self.show_result_summary(ui, state, p);

        let mut rebuild_context = false;
        render_filter_pipeline(ui, state, &mut rebuild_context);
        if rebuild_context {
            let _ = state.dispatch_command(CommandRequest::RebuildSearchContext(
                RebuildSearchContextCommand,
            ));
        }

        if run_now {
            match self.mode {
                SearchMode::Dsl => self.run_dsl(state),
                _ => self.run_search(state),
            }
        }

        ui.add_space(4.0);
        if self.mode == SearchMode::Dsl {
            egui::CollapsingHeader::new("DSL reference")
                .id_salt("dsl_reference_section")
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Fields");
                        for col in ["lineNo", "offset", "raw", "byteLength", "rawByteLength"] {
                            ui.code(col);
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Stages");
                        for s in ["where", "context", "select", "sort", "limit", "export"] {
                            ui.code(s);
                        }
                    });
                });
        }
        show_highlight_patterns(
            ui,
            state,
            HighlightPatternDto {
                pattern: self.query_text.clone(),
                regex: matches!(self.mode, SearchMode::Regex),
                case_sensitive: self.case_sensitive,
                color: 0,
                enabled: true,
            },
        );
        show_bookmarks(ui, state);

        let has_query_rows = state
            .active()
            .map(|f| !f.query_rows.is_empty())
            .unwrap_or(false);
        if (has_results || has_query_rows) && !is_running {
            self.show_export(ui, state, has_results, has_query_rows);
        }
    }

    /// How the last run went, and the controls for stepping through its hits.
    fn show_result_summary(&mut self, ui: &mut egui::Ui, state: &mut AppState, p: &Palette) {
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
    fn show_export(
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
    fn show_search_history(&mut self, ui: &mut egui::Ui) {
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
    fn history_entry(&self) -> SearchHistoryEntry {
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
    fn remember_search(&mut self) {
        let entry = self.history_entry();
        rust_log_view::infra::settings::remember_search_in(&mut self.search_history, entry);
    }

    /// R-2: contextual completion for the DSL editor.
    ///
    /// `dsl_completion` has existed in the application layer since the DSL
    /// shipped but was never called from the UI. Candidates are requested
    /// through the command bus (per the UI command policy) and inserted by
    /// replacing the partial identifier under the caret.
    fn show_dsl_completions(
        &mut self,
        ui: &mut egui::Ui,
        state: &mut AppState,
        cursor_char: Option<usize>,
        editor_focused: bool,
    ) {
        if !editor_focused {
            self.dsl_completions.clear();
            return;
        }
        let Some(cursor_char) = cursor_char else {
            return;
        };
        let cursor_byte = char_to_byte_index(&self.dsl_text, cursor_char);

        // Only re-query when the text or caret actually moved: the proposal
        // pass walks the prefix, and this runs every frame.
        let key = (self.dsl_text.clone(), cursor_byte);
        if self.dsl_completion_key.as_ref() != Some(&key) {
            let schema = state.active().and_then(|f| f.schema.clone());
            self.dsl_completions =
                match state.dispatch_command(CommandRequest::CompleteDsl(CompleteDslCommand {
                    query: self.dsl_text.clone(),
                    cursor: cursor_byte,
                    schema,
                })) {
                    Ok(result) => match result.payload {
                        CommandPayload::DslCompletions(items) => items,
                        CommandPayload::None => Vec::new(),
                    },
                    Err(_) => Vec::new(),
                };
            self.dsl_completion_key = Some(key);
        }

        if self.dsl_completions.is_empty() {
            return;
        }

        let mut chosen: Option<String> = None;
        ui.horizontal_wrapped(|ui| {
            for item in self.dsl_completions.iter().take(MAX_COMPLETION_CHIPS) {
                let label = match &item.detail {
                    Some(d) => format!("{} : {d}", item.text),
                    None => item.text.clone(),
                };
                if ui.small_button(&item.text).on_hover_text(label).clicked() {
                    chosen = Some(item.text.clone());
                }
            }
        });

        if let Some(text) = chosen {
            let inserted_at = insert_completion(&mut self.dsl_text, cursor_byte, &text);
            // Force a refresh on the next frame against the new text.
            self.dsl_completion_key = None;
            self.dsl_completions.clear();
            let _ = inserted_at;
        }
    }

    /// R-2: show the parse diagnostic with its real line / column so the
    /// user can find the offending token.
    fn show_dsl_diagnostics(&mut self, ui: &mut egui::Ui, _state: &mut AppState) {
        if self.dsl_text.trim().is_empty() {
            self.dsl_diagnostic = None;
            return;
        }
        if self.dsl_diagnostic.as_ref().map(|(t, _)| t) != Some(&self.dsl_text) {
            self.dsl_diagnostic = Some((self.dsl_text.clone(), diagnose_dsl(&self.dsl_text)));
        }
        let Some((_, Some(d))) = &self.dsl_diagnostic else {
            return;
        };
        ui.colored_label(
            ui.visuals().error_fg_color,
            format!("Line {}, column {}: {}", d.line, d.column, d.message),
        );
        if let Some(excerpt) = &d.excerpt {
            ui.label(egui::RichText::new(excerpt).monospace().small());
        }
    }

    pub fn run_search(&mut self, state: &mut AppState) {
        // N-19: the Filter BUTTON is disabled while work is in flight, but
        // the `filter.apply` command (Ctrl+F, palette) reaches here directly.
        if state.active_search_running() || state.active_query_running() {
            state.notify_error(
                "A search is still running. Press Esc to cancel it, or wait, then search again.",
            );
            return;
        }
        let do_filter = self.filter_within_results && mode_allows_incremental_filtering(self.mode);

        if do_filter {
            // Pre-validate with the SAME compilation the engine and the
            // filter pipeline use (CompiledFilter) — a separate validator
            // regex would drift from what actually runs.
            if matches!(self.mode, SearchMode::Regex)
                && let Err(e) = rust_log_view::domain::filter_pipeline::CompiledFilter::regex(
                    &self.query_text,
                    self.case_sensitive,
                )
            {
                state.notify_error(format!("Check the regular expression: {e}"));
                return;
            }
            self.remember_search();
            let applied = build_applied_filter(self);
            let pattern = match &applied.stage {
                FilterStage::Contains { pattern, .. } => SearchPattern::Contains(pattern.clone()),
                FilterStage::Regex { pattern, .. } => SearchPattern::Regex(pattern.clone()),
                _ => SearchPattern::Contains(String::new()),
            };
            let description = describe_query(self);
            let _ = state.dispatch_command(CommandRequest::ApplyFilter(ApplyFilterCommand {
                applied,
                pattern,
                case_sensitive: self.case_sensitive,
                description,
            }));
            return;
        }

        if state.active().is_none() {
            return;
        }
        let query = match build_query(self) {
            Ok(q) => q,
            Err(e) => {
                state.notify_error(e);
                return;
            }
        };
        self.remember_search();
        let initial_filter = build_applied_filter(self);
        let description = describe_query(self);
        let dispatched =
            match state.dispatch_command(CommandRequest::ExecuteSearch(SearchQueryCommand {
                query,
                initial_filter,
                description: description.clone(),
            })) {
                Ok(r) => r,
                Err(e) => {
                    state.notify_error(format!("Could not start the search: {e}"));
                    return;
                }
            };
        if dispatched.view_model.error_kind.is_some() {
            state.notify_error(format!("Could not run this search: {description}"));
        }
    }

    pub fn run_dsl(&mut self, state: &mut AppState) {
        if state.active().is_none() {
            return;
        }
        if state.active_search_running() || state.active_query_running() {
            state.notify_error(
                "A search is still running. Press Esc to cancel it, or wait, then run the query.",
            );
            return;
        }
        let dsl = self.dsl_text.clone();
        let tab_id = state.workspace.tabs.active_tab.unwrap_or_default();
        let dispatched =
            match state.dispatch_command(CommandRequest::ExecuteDsl(ExecuteDslCommand {
                tab_id,
                query: dsl.clone(),
                options: rust_log_view::application::DslExecutionOptions { stream_rows: true },
            })) {
                Ok(r) => r,
                Err(e) => {
                    state.notify_error(format!("Could not run the query: {e}"));
                    return;
                }
            };
        if dispatched.view_model.error_kind.is_some() {
            state.notify_error("Enter a query to run");
        }
    }

    fn save_results(&mut self, state: &mut AppState) {
        let format = self.export_format;
        let before = self.before_lines;
        let after = self.after_lines;

        let path = match rfd::FileDialog::new()
            .add_filter(format.label(), &[format.extension()])
            .save_file()
        {
            Some(p) => p,
            None => return,
        };

        let Some(file) = state.active() else {
            return;
        };

        let config = ExportConfig {
            format,
            output_path: path,
            include_byte_offset: false,
            include_line_number: true,
            encoding: self.export_encoding,
        };

        // Stream matches + context straight from the mmap to the output
        // file. Never materializes the context expansion, so a million-hit
        // export no longer spikes memory (S-10 / roadmap item 16).
        let context = ContextConfig { before, after };
        match file
            .domain
            .log_file
            .export_context_streaming(&file.search_matches, &context, &config)
        {
            Ok(written) => {
                state.notify_info(format!("Saved {} lines", theme::format_count(written)))
            }
            Err(e) => state.notify_error(format!("Could not save: {e}")),
        }
    }

    /// R-4: write the DSL result table to disk. Columns come from the
    /// query's `select`, so the file mirrors exactly what the user sees.
    fn save_dsl_rows(&mut self, state: &mut AppState) {
        let format = self.export_format;
        let encoding = self.export_encoding;

        let path = match rfd::FileDialog::new()
            .add_filter(format.label(), &[format.extension()])
            .set_file_name(format!("dsl-result.{}", format.extension()))
            .save_file()
        {
            Some(p) => p,
            None => return,
        };

        let Some(file) = state.active() else {
            return;
        };
        let columns = if file.query_columns.is_empty() {
            file.query_rows
                .first()
                .map(|r| r.columns.clone())
                .unwrap_or_default()
        } else {
            file.query_columns.clone()
        };
        let result =
            rust_log_view::infra::export_writer::ExportWriter::write_query_rows_with_format(
                &columns,
                &file.query_rows,
                &path,
                encoding,
                format,
            );
        match result {
            Ok(written) => {
                state.notify_info(format!("Saved {} rows", theme::format_count(written)))
            }
            Err(e) => state.notify_error(format!("Could not save: {e}")),
        }
    }
}

/// Parse `text` and describe the failure, if any (R-2).
fn diagnose_dsl(text: &str) -> Option<DslDiagnostic> {
    match rust_log_view::domain::query::parse(text) {
        Ok(_) => None,
        Err(rust_log_view::error::LogViewError::DslSyntax {
            message,
            line,
            column,
        }) => Some(DslDiagnostic {
            excerpt: source_excerpt(text, line, column),
            message,
            line,
            column,
        }),
        // Semantic failures (unknown column, bad regex) carry no position;
        // report them at the start so the message is still visible.
        Err(other) => Some(DslDiagnostic {
            message: other.to_string(),
            line: 1,
            column: 1,
            excerpt: None,
        }),
    }
}

/// Byte offset of the character at `char_index`, clamped to the end.
///
/// egui reports the caret as a character index while the completion engine
/// slices the query by bytes; mixing them corrupts any query containing a
/// multi-byte character.
fn char_to_byte_index(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map(|(b, _)| b)
        .unwrap_or(text.len())
}

/// Replace the partial identifier ending at `cursor_byte` with `completion`.
/// Returns the caret position after the inserted text.
fn insert_completion(text: &mut String, cursor_byte: usize, completion: &str) -> usize {
    let cursor_byte = cursor_byte.min(text.len());
    let bytes = text.as_bytes();
    let mut start = cursor_byte;
    while start > 0 && {
        let c = bytes[start - 1];
        c.is_ascii_alphanumeric() || c == b'_'
    } {
        start -= 1;
    }
    text.replace_range(start..cursor_byte, completion);
    start + completion.len()
}

/// Render the offending source line with a caret under `column`, so the
/// reported position is visible rather than merely stated (R-2).
fn source_excerpt(text: &str, line: usize, column: usize) -> Option<String> {
    let src_line = text.lines().nth(line.saturating_sub(1))?;
    let pad = column.saturating_sub(1).min(src_line.chars().count());
    Some(format!("{src_line}\n{}^", " ".repeat(pad)))
}

/// Returns true if the given `SearchMode` supports incremental filtering
/// (i.e., filtering within existing results). Avoids a heap allocation for
/// the common per-frame check in `show()`.
fn mode_allows_incremental_filtering(mode: SearchMode) -> bool {
    matches!(mode, SearchMode::Contains | SearchMode::Regex)
}

/// R-8: editor for the standing colour-coded highlight patterns.
///
/// These are independent of the search: they stay on screen across searches
/// and tabs, which is the point — marking every `ERROR` red while you search
/// for something else is exactly the workflow a log viewer needs.
#[expect(clippy::too_many_lines, reason = "legacy")]
fn show_highlight_patterns(ui: &mut egui::Ui, state: &mut AppState, current: HighlightPatternDto) {
    egui::CollapsingHeader::new(format!("Highlights {}", state.highlight_patterns.len()))
        .id_salt("highlight_patterns_section")
        .show(ui, |ui| {
            let mut changed = false;
            let mut remove_idx: Option<usize> = None;
            for (idx, pattern) in state.highlight_patterns.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut pattern.enabled, "").changed() {
                        changed = true;
                    }
                    let palette = Palette::for_ui(ui);
                    let swatch = super::highlight_slot_color(pattern.color, palette);
                    egui::ComboBox::from_id_salt(("highlight_color", idx))
                        .width(74.0)
                        .selected_text(
                            egui::RichText::new(
                                super::HIGHLIGHT_PALETTE_NAMES[(pattern.color as usize)
                                    % super::HIGHLIGHT_PALETTE_NAMES.len()],
                            )
                            .background_color(swatch),
                        )
                        .show_ui(ui, |ui| {
                            for (slot, name) in super::HIGHLIGHT_PALETTE_NAMES.iter().enumerate() {
                                let label = egui::RichText::new(*name).background_color(
                                    super::highlight_slot_color(slot as u8, palette),
                                );
                                if ui
                                    .selectable_label(pattern.color as usize == slot, label)
                                    .clicked()
                                {
                                    pattern.color = slot as u8;
                                    changed = true;
                                }
                            }
                        });
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut pattern.pattern)
                                .desired_width(120.0)
                                .hint_text("pattern"),
                        )
                        .changed()
                    {
                        changed = true;
                    }
                    if ui
                        .selectable_label(pattern.regex, ".*")
                        .on_hover_text("Treat as a regular expression")
                        .clicked()
                    {
                        pattern.regex = !pattern.regex;
                        changed = true;
                    }
                    if ui
                        .selectable_label(pattern.case_sensitive, "Aa")
                        .on_hover_text("Case sensitive")
                        .clicked()
                    {
                        pattern.case_sensitive = !pattern.case_sensitive;
                        changed = true;
                    }
                    if ui.small_button("✕").clicked() {
                        remove_idx = Some(idx);
                    }
                });
                // A regex the user is still typing is not an error worth
                // shouting about, but a saved broken one silently
                // highlights nothing — say so next to the field.
                if pattern.regex
                    && !pattern.pattern.is_empty()
                    && regex::Regex::new(&pattern.pattern).is_err()
                {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        "  Check this regular expression",
                    );
                }
            }
            ui.horizontal(|ui| {
                if ui.button("Add").clicked() {
                    let color = state.highlight_patterns.len() as u8
                        % super::HIGHLIGHT_PALETTE_NAMES.len() as u8;
                    state.highlight_patterns.push(HighlightPatternDto {
                        color,
                        ..HighlightPatternDto::default()
                    });
                    changed = true;
                }
                // The most common way to want a highlight is "the thing I
                // just typed into the search box".
                if !current.pattern.trim().is_empty()
                    && ui
                        .button("Add search text")
                        .on_hover_text("Highlight what is in the search box")
                        .clicked()
                {
                    let color = state.highlight_patterns.len() as u8
                        % super::HIGHLIGHT_PALETTE_NAMES.len() as u8;
                    state.highlight_patterns.push(HighlightPatternDto {
                        color,
                        ..current.clone()
                    });
                    changed = true;
                }
            });
            if let Some(idx) = remove_idx {
                state.highlight_patterns.remove(idx);
                changed = true;
            }
            if changed {
                state.touch_highlight_patterns();
            }
        });
}

/// R-8: the bookmark list — mark lines while reading, come back to them
/// later. Jumping switches to the Log view at that line.
fn show_bookmarks(ui: &mut egui::Ui, state: &mut AppState) {
    let bookmarks: Vec<u64> = match state.active() {
        Some(file) => file.bookmarks.iter().copied().collect(),
        None => return,
    };
    egui::CollapsingHeader::new(format!("Bookmarks {}", bookmarks.len()))
        .id_salt("bookmarks_section")
        .default_open(!bookmarks.is_empty())
        .show(ui, |ui| {
            if bookmarks.is_empty() {
                ui.small("Ctrl+B bookmarks the selected line.");
                return;
            }
            let mut jump_to: Option<u64> = None;
            let mut remove: Option<u64> = None;
            egui::ScrollArea::vertical()
                .id_salt("bookmarks_scroll")
                .max_height(160.0)
                .show(ui, |ui| {
                    for line_no in &bookmarks {
                        ui.horizontal(|ui| {
                            if ui
                                .selectable_label(
                                    false,
                                    format!("Line {}", theme::format_count(*line_no)),
                                )
                                .on_hover_text("Go to this line")
                                .clicked()
                            {
                                jump_to = Some(*line_no);
                            }
                            if ui.small_button("✕").clicked() {
                                remove = Some(*line_no);
                            }
                        });
                    }
                });
            ui.horizontal(|ui| {
                if ui.button("‹ Previous").on_hover_text("Shift+F2").clicked() {
                    state.dispatch(Action::PrevBookmark);
                }
                if ui.button("Next ›").on_hover_text("F2").clicked() {
                    state.dispatch(Action::NextBookmark);
                }
                if ui.button("Clear").clicked() {
                    state.dispatch(Action::ClearBookmarks);
                }
            });
            if let Some(line_no) = jump_to {
                state.dispatch(Action::JumpToLine { line_no });
            }
            if let Some(line_no) = remove {
                state.dispatch(Action::ToggleBookmark {
                    line_no: Some(line_no),
                });
            }
        });
}

#[expect(clippy::too_many_lines, reason = "legacy")]
fn render_filter_pipeline(ui: &mut egui::Ui, state: &mut AppState, rebuild_context: &mut bool) {
    let Some(file) = state.active_mut() else {
        return;
    };
    if file.applied_filters.is_empty() {
        return;
    }
    ui.add_space(6.0);
    theme::section_label(ui, "Filter stages");

    let mut remove_idx: Option<usize> = None;
    let mut move_up_idx: Option<usize> = None;
    let mut move_down_idx: Option<usize> = None;
    let mut select_idx: Option<usize> = None;
    let active_idx = file.active_filter_idx;

    for (idx, filter) in file.applied_filters.iter().enumerate() {
        ui.horizontal(|ui| {
            let can_up = idx > 0;
            let can_down = idx + 1 < file.applied_filters.len();
            if ui
                .add_enabled(can_up, egui::Button::new("↑").small())
                .on_hover_text("Move up")
                .clicked()
            {
                move_up_idx = Some(idx);
            }
            if ui
                .add_enabled(can_down, egui::Button::new("↓").small())
                .on_hover_text("Move down")
                .clicked()
            {
                move_down_idx = Some(idx);
            }
            let is_active = active_idx == Some(idx);
            if ui
                .selectable_label(
                    is_active,
                    format!(
                        "{}. {}",
                        idx + 1,
                        theme::shorten_middle(&filter.label, FILTER_LABEL_CHARS)
                    ),
                )
                .on_hover_text(format!("{}\nClick to highlight its matches", filter.label))
                .clicked()
            {
                select_idx = Some(idx);
            }
            if ui
                .small_button("✕")
                .on_hover_text("Remove this stage")
                .clicked()
            {
                remove_idx = Some(idx);
            }
        });
    }

    if let Some(idx) = select_idx {
        let _ = state.dispatch_command(CommandRequest::UpdateHighlight(UpdateHighlightCommand {
            active_filter_idx: Some(idx),
        }));
    }
    if let Some(idx) = move_up_idx {
        if let Some(file) = state.active_mut() {
            let old_active = file.active_filter_idx;
            file.applied_filters.swap(idx, idx - 1);
            file.active_filter_idx = match old_active {
                Some(a) if a == idx => Some(idx - 1),
                Some(a) if a == idx - 1 => Some(idx),
                other => other,
            };
            state.recompute_active_filters();
        }
        *rebuild_context = true;
    }
    if let Some(idx) = move_down_idx {
        if let Some(file) = state.active_mut() {
            let old_active = file.active_filter_idx;
            file.applied_filters.swap(idx, idx + 1);
            file.active_filter_idx = match old_active {
                Some(a) if a == idx => Some(idx + 1),
                Some(a) if a == idx + 1 => Some(idx),
                other => other,
            };
            state.recompute_active_filters();
        }
        *rebuild_context = true;
    }
    if let Some(idx) = remove_idx {
        let old_active = state.active().and_then(|f| f.active_filter_idx);
        let mut new_len = 0usize;
        if let Some(file) = state.active_mut() {
            file.applied_filters.remove(idx);
            new_len = file.applied_filters.len();
        }
        state.recompute_active_filters();
        if let Some(file) = state.active_mut() {
            file.active_filter_idx = match old_active {
                Some(a) if a == idx && !file.applied_filters.is_empty() => {
                    Some(idx.min(new_len - 1))
                }
                Some(a) if a == idx => None,
                Some(a) if a > idx => Some(a - 1),
                other => other,
            };
        }
        *rebuild_context = true;
    }
}

fn build_applied_filter(panel: &LogSelectionPolicyView) -> AppliedFilter {
    let input = LogSelectionInput {
        query_text: panel.query_text.clone(),
        dsl_text: panel.dsl_text.clone(),
        case_sensitive: panel.case_sensitive,
        line_range_start: panel.line_range_start.clone(),
        line_range_end: panel.line_range_end.clone(),
        options: panel.match_options(),
    };
    let stage = policy_for(panel.mode.to_domain_mode()).build_stage(&input);
    let label = describe_query(panel);
    AppliedFilter { stage, label }
}

fn build_query(panel: &LogSelectionPolicyView) -> Result<SearchQuery, String> {
    let pattern = match panel.mode {
        SearchMode::Contains => SearchPattern::Contains(panel.query_text.clone()),
        SearchMode::Regex => SearchPattern::Regex(panel.query_text.clone()),
        SearchMode::LineRange => SearchPattern::Contains(String::new()),
        SearchMode::Dsl => return Err("DSL handled separately".into()),
    };

    let line_range = if panel.mode == SearchMode::LineRange {
        let start: u64 = panel
            .line_range_start
            .parse()
            .map_err(|_| "Enter a line number to start from")?;
        let end: u64 = panel
            .line_range_end
            .parse()
            .map_err(|_| "Enter a line number to end at")?;
        Some(start..=end)
    } else {
        None
    };

    Ok(SearchQuery {
        pattern,
        line_range,
        offset_range: None,
        case_sensitive: panel.case_sensitive,
        options: panel.match_options(),
    })
}

/// A two-state option shown as a chip, so a row of them stays one line.
fn toggle(ui: &mut egui::Ui, value: &mut bool, label: &str, hover: &str) {
    if ui
        .selectable_label(*value, label)
        .on_hover_text(hover)
        .clicked()
    {
        *value = !*value;
    }
}

fn describe_query(panel: &LogSelectionPolicyView) -> String {
    let suffix = panel.match_options().label_suffix();
    match panel.mode {
        SearchMode::Contains => format!("text: {}{suffix}", panel.query_text),
        SearchMode::Regex => format!("regex: {}{suffix}", panel.query_text),
        SearchMode::LineRange => format!(
            "lines: {}..{}",
            panel.line_range_start, panel.line_range_end
        ),
        SearchMode::Dsl => format!("dsl: {}", panel.dsl_text.trim()),
    }
}

impl Default for LogSelectionPolicyView {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn char_cursor_maps_to_the_right_byte_for_multibyte_text() {
        let text = "where raw.contains(\"日本語\")";
        // Caret right after the opening quote.
        let chars: Vec<char> = text.chars().collect();
        let quote_idx = chars.iter().position(|&c| c == '"').unwrap() + 1;
        let byte = char_to_byte_index(text, quote_idx);
        assert!(text.is_char_boundary(byte));
        assert!(text[..byte].ends_with('"'));
    }

    #[test]
    fn char_cursor_past_the_end_clamps() {
        let text = "abc";
        assert_eq!(char_to_byte_index(text, 99), text.len());
    }

    #[test]
    fn completion_replaces_the_partial_identifier() {
        let mut text = String::from("where lineN");
        let end = text.len();
        let caret = insert_completion(&mut text, end, "lineNo");
        assert_eq!(text, "where lineNo");
        assert_eq!(caret, text.len());
    }

    #[test]
    fn completion_after_a_dot_keeps_the_receiver() {
        let mut text = String::from("where raw.con");
        let end = text.len();
        insert_completion(&mut text, end, "contains");
        assert_eq!(text, "where raw.contains");
    }

    #[test]
    fn completion_at_a_boundary_inserts_without_deleting() {
        let mut text = String::from("where lineNo > 0 | ");
        let end = text.len();
        insert_completion(&mut text, end, "limit");
        assert_eq!(text, "where lineNo > 0 | limit");
    }

    #[test]
    fn completion_mid_text_only_touches_the_word_before_the_caret() {
        let mut text = String::from("where lin | limit 10");
        let caret = "where lin".len();
        insert_completion(&mut text, caret, "lineNo");
        assert_eq!(text, "where lineNo | limit 10");
    }

    #[test]
    fn source_excerpt_points_at_the_column() {
        let text = "where lineNo > 0\n| bogus 3";
        let excerpt = source_excerpt(text, 2, 3).unwrap();
        let lines: Vec<&str> = excerpt.split('\n').collect();
        assert_eq!(lines[0], "| bogus 3");
        assert_eq!(lines[1], "  ^");
    }

    #[test]
    fn source_excerpt_ignores_an_out_of_range_line() {
        assert!(source_excerpt("where x == 1", 9, 1).is_none());
    }

    // ── R-8: match modifiers, history ───────────────────────────────────

    use rust_log_view::infra::settings::MAX_SEARCH_HISTORY;

    fn panel_with(pattern: &str, mode: SearchMode) -> LogSelectionPolicyView {
        let mut p = LogSelectionPolicyView::new();
        p.query_text = pattern.to_string();
        p.mode = mode;
        p
    }

    #[test]
    fn ctrl_f_leaves_line_range_mode_but_keeps_dsl() {
        let mut panel = panel_with("x", SearchMode::LineRange);
        panel.request_focus();
        assert!(panel.mode == SearchMode::Contains);
        assert!(panel.focus_pending);

        let mut panel = panel_with("x", SearchMode::Dsl);
        panel.request_focus();
        assert!(panel.mode == SearchMode::Dsl);
    }

    #[test]
    fn match_options_only_apply_to_the_textual_modes() {
        let mut panel = panel_with("x", SearchMode::Contains);
        panel.whole_word = true;
        panel.exclude = true;
        assert_eq!(
            panel.match_options(),
            MatchOptions {
                whole_word: true,
                invert: true
            }
        );
        panel.mode = SearchMode::LineRange;
        assert_eq!(panel.match_options(), MatchOptions::default());
        panel.mode = SearchMode::Dsl;
        assert_eq!(panel.match_options(), MatchOptions::default());
    }

    #[test]
    fn the_applied_filter_carries_the_modifiers() {
        let mut panel = panel_with("err", SearchMode::Contains);
        panel.whole_word = true;
        let applied = build_applied_filter(&panel);
        match applied.stage {
            FilterStage::Contains { options, .. } => assert!(options.whole_word),
            other => panic!("expected a Contains stage, got {other:?}"),
        }
        // The label says so too, or the pipeline list would show two
        // identical-looking stages that behave differently.
        assert!(applied.label.contains("[word]"), "{}", applied.label);
    }

    #[test]
    fn the_search_query_carries_the_modifiers() {
        let mut panel = panel_with("noise", SearchMode::Regex);
        panel.exclude = true;
        let query = build_query(&panel).unwrap();
        assert!(query.options.invert);
    }

    #[test]
    fn history_records_the_search_with_its_modifiers() {
        let mut panel = panel_with("ERROR", SearchMode::Regex);
        panel.whole_word = true;
        panel.remember_search();
        assert_eq!(panel.search_history.len(), 1);
        let entry = &panel.search_history[0];
        assert_eq!(entry.pattern, "ERROR");
        assert!(entry.regex && entry.whole_word);
    }

    #[test]
    fn history_moves_a_repeat_to_the_front_instead_of_duplicating() {
        let mut panel = panel_with("a", SearchMode::Contains);
        panel.remember_search();
        panel.query_text = "b".into();
        panel.remember_search();
        panel.query_text = "a".into();
        panel.remember_search();
        assert_eq!(panel.search_history.len(), 2);
        assert_eq!(panel.search_history[0].pattern, "a");
    }

    #[test]
    fn history_ignores_an_empty_pattern_and_stays_capped() {
        let mut panel = panel_with("   ", SearchMode::Contains);
        panel.remember_search();
        assert!(panel.search_history.is_empty());
        for i in 0..(MAX_SEARCH_HISTORY + 5) {
            panel.query_text = format!("p{i}");
            panel.remember_search();
        }
        assert_eq!(panel.search_history.len(), MAX_SEARCH_HISTORY);
    }
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;

    #[test]
    fn a_valid_query_has_no_diagnostic() {
        assert!(diagnose_dsl("where raw.contains(\"ERROR\") | limit 10").is_none());
    }

    #[test]
    fn a_syntax_error_carries_its_position_and_excerpt() {
        let d = diagnose_dsl("where lineNo > 0\n| bogus 3").expect("diagnostic");
        assert_eq!((d.line, d.column), (2, 3));
        let excerpt = d.excerpt.expect("excerpt");
        assert!(excerpt.starts_with("| bogus 3"));
        assert!(excerpt.contains('^'));
    }

    #[test]
    fn an_empty_query_is_reported_rather_than_ignored() {
        assert!(diagnose_dsl("   ").is_some());
    }
}
