//! Commands and their effects: search and DSL jobs, the filter pipeline and search context.

use super::*;

impl AppState {
    pub fn dispatch(&mut self, action: Action) {
        WorkspaceController::apply(self, action);
    }

    /// Single entry point for application-level commands: route through
    /// `CommandBus`, then apply the returned `CommandEffect` against this
    /// state. UI code should never call `CommandBus::dispatch` directly —
    /// going through this method guarantees that side-effects (search
    /// thread spawn, filter mutations, …) actually run.
    pub fn dispatch_command(
        &mut self,
        request: CommandRequest,
    ) -> Result<CommandDispatchResult, CommandBusError> {
        let result = CommandBus::dispatch(request)?;
        self.apply_effect(result.effect.clone());
        Ok(result)
    }

    pub(super) fn apply_effect(&mut self, effect: CommandEffect) {
        match effect {
            CommandEffect::None => {}
            CommandEffect::JumpToLine(line_no) => {
                self.dispatch(Action::JumpToLine { line_no });
            }
            CommandEffect::ReopenWithEncoding(encoding) => {
                self.change_active_encoding(encoding);
            }
            CommandEffect::StartSearch(effect) => {
                self.start_search_job(*effect);
            }
            CommandEffect::StartDsl(effect) => {
                self.start_dsl_job(*effect);
            }
            CommandEffect::ApplyInMemoryFilter(effect) => {
                self.apply_in_memory_filter(*effect);
            }
            CommandEffect::ClearFilterPipeline => {
                self.clear_filter_pipeline_internal();
            }
            CommandEffect::UndoFilterPipeline => {
                self.undo_filter_pipeline_internal();
            }
            CommandEffect::RebuildSearchContext => {
                self.rebuild_search_context();
            }
            CommandEffect::UpdateActiveHighlight { active_filter_idx } => {
                if let Some(file) = self.active_mut() {
                    file.active_filter_idx = match (file.active_filter_idx, active_filter_idx) {
                        (Some(current), Some(requested)) if current == requested => None,
                        (_, requested) => requested,
                    };
                    file.search_generation = file.search_generation.wrapping_add(1);
                }
            }
        }
    }

    /// Spawn a background thread that runs the search engine and pushes
    /// progress / matches / completion through the per-tab channel.
    pub(super) fn start_search_job(&mut self, effect: StartSearchEffect) {
        use crossbeam_channel::bounded;
        use rust_log_view::infra::search_engine::cancel_pair;

        let StartSearchEffect {
            query,
            initial_filter,
            description,
        } = effect;
        if self.active().is_none() {
            return;
        }
        self.debug_log
            .info(format!("Search started: {description}"));

        let Some(file) = self.active_mut() else {
            return;
        };
        if file.search_running {
            return;
        }
        file.reset_search_results();
        file.pending_initial_filter = Some(initial_filter);
        file.search_scanned = 0;
        file.search_cancelled = false;
        file.search_truncated = false;
        file.search_running = true;
        // Clear DSL result state symmetrically with `start_dsl_job` (which
        // clears the search state). The results view prefers `query_rows`
        // when non-empty, so stale DSL rows would hide this search's
        // results entirely (N-7).
        file.query_rows.clear();
        file.query_columns.clear();
        file.query_error = None;
        file.query_result_view = None;
        file.query_audit = None;
        file.ui.show_in(ActiveView::SearchResults);

        let index = file.domain.log_file.index.clone();
        let path = file.domain.log_file.path.clone();
        let encoding = file.domain.log_file.encoding;

        let (token, handle) = cancel_pair();
        file.search_cancel = Some(handle);

        let (tx, rx) = bounded::<SearchMsg>(1024);
        file.search_rx = Some(rx);
        let waker = self.repaint.clone();
        // Sync the workspace `view_mode` after the borrow is dropped.
        self.workspace.view_mode = ViewMode::Search;

        std::thread::spawn(move || {
            use rust_log_view::infra::reader::FileReader;
            use rust_log_view::infra::search_engine::SearchEngine;

            let reader = match FileReader::open(&path, encoding) {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(SearchMsg::Error(e.to_string()));
                    waker.wake();
                    return;
                }
            };
            let mut since_wake = 0u32;
            let result = SearchEngine::search(&index, &reader, &query, &token, |m| {
                let _ = tx.send(SearchMsg::Match(m.clone()));
                // Nudge the UI often enough that it keeps draining the
                // bounded channel even on a background tab (N-10).
                since_wake += 1;
                if since_wake >= WAKE_EVERY_N_MESSAGES {
                    since_wake = 0;
                    waker.wake();
                }
            });
            match result {
                Ok(r) => {
                    let _ = tx.send(SearchMsg::Done {
                        scanned: r.scanned_lines,
                        cancelled: r.cancelled,
                        truncated: r.truncated,
                    });
                }
                Err(e) => {
                    let _ = tx.send(SearchMsg::Error(e.to_string()));
                }
            }
            waker.wake();
        });
    }

    /// Spawn the DSL execution thread and pump rows through the per-tab
    /// query channel.
    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub(super) fn start_dsl_job(&mut self, effect: StartDslEffect) {
        use crossbeam_channel::bounded;
        use rust_log_view::application::{DslExecutionOptions, ExecuteDslCommand};
        use rust_log_view::infra::search_engine::cancel_pair;

        let StartDslEffect { dsl } = effect;
        if self.active().is_none() {
            return;
        }
        self.debug_log
            .info(format!("DSL query started:\n{}", dsl.trim()));

        let tab_id = self.workspace.tabs.active_tab.unwrap_or_default();
        let Some(file) = self.active_mut() else {
            return;
        };
        if file.query_running {
            return;
        }
        file.query_rows.clear();
        file.query_columns.clear();
        file.query_scanned = 0;
        file.query_cancelled = false;
        file.query_error = None;
        file.query_result_view = None;
        file.query_running = true;
        file.ui.show_in(ActiveView::SearchResults);
        file.reset_search_results();
        file.pending_initial_filter = None;

        let index = file.domain.log_file.index.clone();
        let path = file.domain.log_file.path.clone();
        let encoding = file.domain.log_file.encoding;
        let decoder_policy = derive_decoder_policy(file.schema.as_ref(), file.decoder_policy);
        let schema = file.schema.clone();

        let (token, handle) = cancel_pair();
        file.query_cancel = Some(handle);

        let (tx, rx) = bounded::<QueryMsg>(2048);
        file.query_rx = Some(rx);
        let waker = self.repaint.clone();
        self.workspace.view_mode = ViewMode::Search;

        std::thread::spawn(move || {
            use rust_log_view::infra::decoder::build_decoder;
            use rust_log_view::infra::reader::FileReader;
            let reader = match FileReader::open(&path, encoding) {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(QueryMsg::Error(e.to_string()));
                    waker.wake();
                    return;
                }
            };
            let decoder = build_decoder(decoder_policy, schema.as_ref(), encoding);

            let command = ExecuteDslCommand {
                tab_id,
                query: dsl,
                options: DslExecutionOptions { stream_rows: true },
            };
            let dispatch = match CommandBus::dispatch(CommandRequest::ExecuteDsl(command.clone())) {
                Ok(v) => v,
                Err(e) => {
                    let _ = tx.send(QueryMsg::Error(format!("{e:?}")));
                    waker.wake();
                    return;
                }
            };
            let _ = tx.send(QueryMsg::Audit(DslExecutionAuditLog {
                dsl: format!("[{}] {}", dispatch.command_id, command.query),
                elapsed_ms: 0,
                row_count: dispatch.view_model.row_count,
                cancelled: false,
            }));
            let tx2 = tx.clone();
            let row_waker = waker.clone();
            let mut since_wake = 0u32;
            match CommandBus::execute_dsl_stream(
                &command,
                &FileDslRunner::new(&index, &reader, decoder.as_ref()),
                &token,
                &mut |row| {
                    let _ = tx2.send(QueryMsg::Row(row.clone()));
                    since_wake += 1;
                    if since_wake >= WAKE_EVERY_N_MESSAGES {
                        since_wake = 0;
                        row_waker.wake();
                    }
                },
            ) {
                Ok(r) => {
                    let _ = tx.send(QueryMsg::Audit(r.audit_log));
                    let _ = tx.send(QueryMsg::Done {
                        scanned: r.query_result.scanned,
                        cancelled: r.query_result.cancelled,
                        view_model: r.view_model,
                    });
                }
                Err(e) => {
                    let _ = tx.send(QueryMsg::Error(format!("{e:?}")));
                }
            }
            waker.wake();
        });
    }

    /// Append `applied` to the current pipeline, recompute the in-memory
    /// match list, and refresh the context view.
    pub(super) fn apply_in_memory_filter(&mut self, effect: ApplyInMemoryFilterEffect) {
        let ApplyInMemoryFilterEffect {
            applied,
            description,
            ..
        } = effect;
        // N-19: filtering while a search is still streaming appends a stage
        // to a baseline that has not been committed yet, so the pipeline
        // display and `active_filter_idx` end up describing results that
        // never existed. Refuse, visibly, instead of corrupting the state.
        if self.active_search_running() || self.active_query_running() {
            self.notify_error(
                "Filter not applied — a search / DSL query is still running. \
                 Cancel it or wait for it to finish, then filter again.",
            );
            return;
        }
        let mut next_filter_idx = None;
        if let Some(file) = self.active_mut() {
            file.applied_filters.push(applied);
            next_filter_idx = Some(file.applied_filters.len() - 1);
        }
        self.recompute_active_filters();
        if let Some(file) = self.active_mut() {
            file.active_filter_idx = next_filter_idx;
            file.search_cancelled = false;
            file.ui.show_in(ActiveView::SearchResults);
        }
        self.workspace.view_mode = ViewMode::Search;
        self.debug_log.info(format!(
            "Filter within results [{description}]: {} matches now",
            self.active().map(|f| f.search_matches.len()).unwrap_or(0)
        ));
        self.rebuild_search_context();
    }

    pub(super) fn clear_filter_pipeline_internal(&mut self) {
        if let Some(file) = self.active_mut() {
            file.reset_search_results();
            file.search_scanned = 0;
            file.search_context = None;
            // "Clear results" must also drop DSL rows — otherwise the
            // results view keeps showing the old DSL table forever (N-7).
            file.query_rows.clear();
            file.query_columns.clear();
            file.query_error = None;
            file.query_result_view = None;
            file.query_audit = None;
        }
    }

    pub(super) fn undo_filter_pipeline_internal(&mut self) {
        let can_undo = self
            .active()
            .map(|f| f.applied_filters.len() > 1)
            .unwrap_or(false);
        if !can_undo {
            return;
        }
        if let Some(file) = self.active_mut() {
            file.applied_filters.pop();
        }
        self.recompute_active_filters();
        if let Some(file) = self.active_mut() {
            file.active_filter_idx = Some(file.applied_filters.len() - 1);
        }
        self.rebuild_search_context();
    }

    pub(crate) fn rebuild_search_context(&mut self) {
        let before = self.search_context_config.before;
        let after = self.search_context_config.after;
        let desc = describe_active_filter(self);
        let Some(file) = self.active_mut() else {
            return;
        };
        if before == 0 && after == 0 {
            file.search_context = None;
            return;
        }
        if file.search_matches.is_empty() {
            file.search_context = None;
            return;
        }
        let config = ContextConfig { before, after };
        let mut err_msg: Option<String> = None;
        match file
            .domain
            .log_file
            .extract_context(&file.search_matches, &config, desc)
        {
            Ok(result) => {
                file.search_context = Some(result);
            }
            Err(e) => {
                file.search_context = None;
                err_msg = Some(format!("Context expansion error: {e}"));
            }
        }
        if let Some(msg) = err_msg {
            self.notify_error(msg);
        }
    }
}
