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

mod sections;

use sections::*;

mod dsl;
mod results;
mod running;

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
mod tests;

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
