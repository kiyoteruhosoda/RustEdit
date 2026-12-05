//! Running a search or a DSL query and saving the results.

use super::*;

impl LogSelectionPolicyView {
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

    pub(super) fn save_results(&mut self, state: &mut AppState) {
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
    pub(super) fn save_dsl_rows(&mut self, state: &mut AppState) {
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
