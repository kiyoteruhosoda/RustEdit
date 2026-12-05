//! Polling the background jobs: file changes, reload and tail follow, indexing, search and query.

use super::*;

impl AppState {
    /// Poll background channels and update state. Call every frame.
    pub fn poll_background(&mut self) {
        self.poll_index();
        self.poll_search();
        self.poll_query();
        self.poll_file_changes();
        self.poll_reload();
    }

    // ── Reload / tail follow (R-1) ───────────────────────────────────────

    /// Ask the OS whether each open file changed, at most every
    /// [`FILE_CHANGE_POLL`]. Following tabs re-index automatically; the rest
    /// just raise the "changed on disk" flag so the user can reload.
    pub(super) fn poll_file_changes(&mut self) {
        let now = std::time::Instant::now();
        let mut to_reload: Vec<usize> = Vec::new();
        for (idx, file) in self.open_files.iter_mut().enumerate() {
            if file.reload_running {
                continue;
            }
            let due = file
                .last_change_check
                .map(|t| now.duration_since(t) >= FILE_CHANGE_POLL)
                .unwrap_or(true);
            if !due {
                continue;
            }
            file.last_change_check = Some(now);
            if file.domain.log_file.detect_change() == FileChange::Unchanged {
                continue;
            }
            // Re-indexing under a running search would leave the worker
            // scanning a stale index while the UI shows a new one, so the
            // change is only flagged until the work finishes — detection
            // itself still runs, or the "changed on disk" indicator would
            // stay dark for the whole search.
            if file.follow_tail && !file.search_running && !file.query_running {
                to_reload.push(idx);
            } else {
                file.reload_pending = true;
            }
        }
        for idx in to_reload {
            self.start_reload(idx);
        }
    }

    /// Kick off a background re-index of the tab's file.
    ///
    /// An append-only change scans just the new bytes; anything else
    /// (rotation, truncation, in-place rewrite) rebuilds the whole index.
    pub fn start_reload(&mut self, idx: usize) {
        use crossbeam_channel::bounded;

        let Some(file) = self.open_files.get_mut(idx) else {
            return;
        };
        if file.reload_running {
            return;
        }
        let change = file.domain.log_file.detect_change();
        let path = file.domain.log_file.path.clone();
        let encoding = file.domain.log_file.encoding;
        let resume_offset = file.domain.log_file.index.resume_offset();
        let indexed_size = file.domain.log_file.index.file_size;

        file.reload_running = true;
        file.reload_pending = false;
        file.reload_progress = 0.0;
        let (tx, rx) = bounded::<ReloadMsg>(64);
        file.reload_rx = Some(rx);
        let waker = self.repaint.clone();

        std::thread::spawn(move || {
            use rust_log_view::infra::index_builder::IndexBuilder;
            match change {
                FileChange::Appended { new_size } => {
                    let _ = new_size;
                    match IndexBuilder::scan_tail(&path, encoding, resume_offset) {
                        Ok(tail) => {
                            let _ = tx.send(ReloadMsg::Tail(Box::new(tail)));
                        }
                        Err(e) => {
                            let _ = tx.send(ReloadMsg::Error(e.to_string()));
                        }
                    }
                    waker.wake();
                }
                // `Unchanged` still reaches here on an explicit manual
                // reload: rebuild so the user gets a genuine refresh.
                FileChange::Replaced | FileChange::Unchanged => {
                    let total = std::fs::metadata(&path)
                        .map(|m| m.len())
                        .unwrap_or(indexed_size);
                    let tx2 = tx.clone();
                    match IndexBuilder::build(&path, Some(encoding), |bytes| {
                        let _ = tx2.try_send(ReloadMsg::Progress { bytes, total });
                    }) {
                        Ok(idx) => {
                            let _ = tx.send(ReloadMsg::Rebuilt(Box::new(idx)));
                        }
                        Err(e) => {
                            let _ = tx.send(ReloadMsg::Error(e.to_string()));
                        }
                    }
                    waker.wake();
                }
            }
        });
    }

    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub(super) fn poll_reload(&mut self) {
        let cache_path = Self::cache_db_path();
        let mut errors: Vec<String> = Vec::new();
        let mut infos: Vec<String> = Vec::new();
        let mut follow_targets: Vec<usize> = Vec::new();

        for (idx, file) in self.open_files.iter_mut().enumerate() {
            let mut done = false;
            let mut messages: Vec<ReloadMsg> = Vec::new();
            if let Some(rx) = &file.reload_rx {
                while let Ok(msg) = rx.try_recv() {
                    messages.push(msg);
                }
            }
            for msg in messages {
                match msg {
                    ReloadMsg::Progress { bytes, total } => {
                        file.reload_progress = if total > 0 {
                            (bytes as f32 / total as f32).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                    }
                    ReloadMsg::Rebuilt(index) => {
                        let lines = index.total_lines;
                        match file.domain.log_file.adopt_index(*index) {
                            Ok(()) => {
                                infos.push(format!(
                                    "Reloaded {} ({lines} lines)",
                                    file.domain.log_file.path.display()
                                ));
                                // Line numbers may no longer mean the same
                                // thing: results collected against the old
                                // content would highlight the wrong rows.
                                file.reset_search_results();
                                file.search_context = None;
                                file.query_rows.clear();
                                file.query_columns.clear();
                                // Marks past the new end of the file can
                                // only jump nowhere (R-8).
                                file.clamp_bookmarks();
                                file.decode_refresh_nonce =
                                    file.decode_refresh_nonce.saturating_add(1);
                            }
                            Err(e) => errors.push(format!("Reload error: {e}")),
                        }
                        done = true;
                        follow_targets.push(idx);
                    }
                    ReloadMsg::Tail(tail) => {
                        let cache =
                            match rust_log_view::infra::cache::sqlite_cache::SqliteCache::new(
                                cache_path.clone(),
                            ) {
                                Ok(c) => c,
                                Err(e) => {
                                    errors.push(format!("Reload cache error: {e}"));
                                    done = true;
                                    continue;
                                }
                            };
                        if let Err(e) = file.domain.log_file.adopt_tail(&cache, *tail) {
                            errors.push(format!("Reload error: {e}"));
                        } else {
                            file.decode_refresh_nonce = file.decode_refresh_nonce.saturating_add(1);
                        }
                        done = true;
                        follow_targets.push(idx);
                    }
                    ReloadMsg::Error(e) => {
                        errors.push(format!("Reload error: {e}"));
                        done = true;
                    }
                }
            }
            if done {
                file.reload_running = false;
                file.reload_progress = 0.0;
                file.reload_rx = None;
                file.reload_pending = false;
                // Re-poll immediately: the writer may have appended again
                // while we were scanning.
                file.last_change_check = None;
            }
        }

        for idx in follow_targets {
            if let Some(file) = self.open_files.get_mut(idx)
                && file.follow_tail
                && !file.follow_paused
            {
                let last = file.domain.log_file.total_lines();
                if last > 0 {
                    file.ui.selected_line = Some(last);
                    file.ui.scroll_to_line = Some(last);
                }
            }
        }
        for i in infos {
            self.notify_info(i);
        }
        for e in errors {
            self.notify_error(e);
        }
    }

    /// Manual reload of the active tab (command / shortcut).
    pub fn reload_active(&mut self) {
        let Some(idx) = self.workspace.tabs.active_tab else {
            self.notify_error("Reload: no file is open");
            return;
        };
        let Some(file) = self.open_files.get(idx) else {
            return;
        };
        if file.reload_running {
            self.notify_info("Reload already in progress");
            return;
        }
        if file.search_running || file.query_running {
            self.notify_error(
                "Reload not started — a search / DSL query is still running. \
                 Cancel it (Esc) or wait for it to finish.",
            );
            return;
        }
        self.start_reload(idx);
    }

    /// Toggle `tail -f` for the active tab.
    pub fn toggle_follow_tail(&mut self) {
        let Some(file) = self.active_mut() else {
            return;
        };
        file.follow_tail = !file.follow_tail;
        file.follow_paused = false;
        // Force the next poll to look at the file straight away.
        file.last_change_check = None;
        let on = file.follow_tail;
        if on {
            self.notify_info("Follow tail: ON (scroll up to pause)");
        } else {
            self.notify_info("Follow tail: OFF");
        }
    }

    pub fn any_reloading(&self) -> bool {
        self.open_files.iter().any(|f| f.reload_running)
    }

    pub fn any_following(&self) -> bool {
        self.open_files.iter().any(|f| f.follow_tail)
    }

    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub(super) fn poll_index(&mut self) {
        let mut to_remove: Vec<usize> = Vec::new();
        let mut to_add: Vec<(LogFile, PendingOpenMode)> = Vec::new();
        let mut errors: Vec<String> = Vec::new();

        for (i, pending) in self.pending_opens.iter_mut().enumerate() {
            while let Ok(msg) = pending.rx.try_recv() {
                match msg {
                    IndexMsg::Progress { bytes, total } => {
                        pending.progress = if total > 0 {
                            bytes as f32 / total as f32
                        } else {
                            0.0
                        };
                    }
                    IndexMsg::Done(log_file) => {
                        let total = log_file.total_lines();
                        let size = log_file.file_size();
                        self.debug_log.info(format!(
                            "Index complete: {} ({} lines, {:.1} MB)",
                            log_file.path.display(),
                            total,
                            size as f64 / 1_048_576.0
                        ));
                        let mode = match &pending.mode {
                            PendingOpenMode::NewTab => PendingOpenMode::NewTab,
                            PendingOpenMode::ReplaceTab {
                                target_tab_id,
                                snapshot,
                            } => PendingOpenMode::ReplaceTab {
                                target_tab_id: *target_tab_id,
                                snapshot: ActiveFileSnapshot {
                                    view: snapshot.view,
                                    selected_line: snapshot.selected_line,
                                    scroll_to_line: snapshot.scroll_to_line,
                                    schema: snapshot.schema.clone(),
                                    decoder_policy: snapshot.decoder_policy,
                                },
                            },
                        };
                        to_add.push((*log_file, mode));
                        to_remove.push(i);
                    }
                    IndexMsg::Error(e) => {
                        errors.push(format!("Index error ({}): {e}", pending.path.display()));
                        to_remove.push(i);
                    }
                }
            }
        }
        // Remove completed/errored pending opens (in reverse order to preserve indices)
        for i in to_remove.into_iter().rev() {
            self.pending_opens.remove(i);
        }
        for e in errors {
            self.notify_error(e);
        }
        for (log_file, mode) in to_add {
            match mode {
                PendingOpenMode::NewTab => {
                    // Auto-load any saved schema for this file path.
                    let schema = crate::ui::schema_panel::try_load_for(&log_file.path);
                    let tab_id = self.alloc_tab_id();
                    // A project waiting on this file hands over its
                    // bookmarks now that there is a tab to hold them (R-8).
                    let pending_project = self
                        .pending_projects
                        .iter()
                        .position(|p| p.path == log_file.path)
                        .map(|i| self.pending_projects.remove(i));
                    let mut open = OpenFile::new(log_file, tab_id);
                    if let Some(project) = pending_project {
                        open.bookmarks = project.bookmarks.into_iter().collect();
                        open.clamp_bookmarks();
                    }
                    if let Some(s) = schema {
                        let cols = s.columns.len();
                        let name = s.name.clone();
                        open.schema = Some(s);
                        self.debug_log
                            .info(format!("Auto-loaded schema: {name} ({cols} columns)"));
                    }
                    self.open_files.push(open);
                    self.dispatch(Action::CreateTab {
                        index: self.open_files.len() - 1,
                    });
                }
                PendingOpenMode::ReplaceTab {
                    target_tab_id,
                    snapshot,
                } => {
                    // Resolve the REQUESTING tab by its stable id — never
                    // "whatever is active now" (N-4). If the tab was closed
                    // mid-index, the result is simply discarded.
                    let Some(idx) = self
                        .open_files
                        .iter()
                        .position(|f| f.tab_id == target_tab_id)
                    else {
                        self.debug_log.info(format!(
                            "Discarding re-encode result for closed tab: {}",
                            log_file.path.display()
                        ));
                        continue;
                    };
                    // Stop the outgoing OpenFile's background workers before
                    // replacing it — dropping the CancelHandle does NOT set
                    // the flag, and an orphaned search/DSL thread would keep
                    // scanning the old file to EOF (close_file does the same).
                    self.open_files[idx].cancel_search();
                    self.open_files[idx].cancel_query();
                    // Keep the tab id (same logical tab) but advance the
                    // decode nonce past the old file's so render caches
                    // keyed by (tab_id, nonce) can't serve stale lines.
                    let old_nonce = self.open_files[idx].decode_refresh_nonce;
                    let mut open = OpenFile::new(log_file, target_tab_id);
                    open.ui.view = snapshot.view;
                    open.ui.selected_line = snapshot.selected_line;
                    open.ui.scroll_to_line = snapshot.scroll_to_line.and_then(|ln| {
                        Self::normalize_line_target(open.domain.log_file.total_lines(), ln)
                    });
                    open.decode_refresh_nonce = old_nonce.saturating_add(1);
                    open.schema = snapshot.schema;
                    open.decoder_policy = snapshot.decoder_policy;
                    self.open_files[idx] = open;
                }
            }
        }
    }

    pub(super) fn poll_search(&mut self) {
        let mut just_finished: Vec<usize> = Vec::new();
        let mut nav_sync_targets: Vec<usize> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        let mut truncation_notices: Vec<String> = Vec::new();
        for (idx, file) in self.open_files.iter_mut().enumerate() {
            let mut done = false;
            let mut is_error = false;
            if let Some(rx) = &file.search_rx {
                while let Ok(msg) = rx.try_recv() {
                    match msg {
                        SearchMsg::Match(m) => {
                            // Unique while the search runs (history only
                            // takes a reference at completion) — no copy.
                            Arc::make_mut(&mut file.search_matches).push(m);
                        }
                        SearchMsg::Done {
                            scanned,
                            cancelled,
                            truncated,
                        } => {
                            file.search_scanned = scanned;
                            file.search_running = false;
                            file.search_cancelled = cancelled;
                            file.search_truncated = truncated;
                            if truncated {
                                truncation_notices.push(format!(
                                    "Search stopped at {} matches — the list is incomplete; \
                                     refine the pattern to narrow it down",
                                    file.search_matches.len()
                                ));
                            }
                            self.debug_log.info(format!(
                                "Search done: {} matches, {scanned} lines scanned{}{}",
                                file.search_matches.len(),
                                if cancelled { " (cancelled)" } else { "" },
                                if truncated { " (truncated)" } else { "" }
                            ));
                            done = true;
                        }
                        SearchMsg::Error(e) => {
                            errors.push(format!("Search error: {e}"));
                            file.search_running = false;
                            is_error = true;
                            done = true;
                        }
                    }
                }
            }
            if done {
                nav_sync_targets.push(idx);
                if is_error {
                    file.pending_initial_filter = None;
                } else if let Some(filter) = file.pending_initial_filter.take() {
                    // Commit the fresh-search result as the pipeline baseline.
                    // Arc clone — a refcount bump, not a copy of the (up to
                    // a million entry) match list.
                    file.search_history.push(Arc::clone(&file.search_matches));
                    file.applied_filters.push(filter);
                    file.active_filter_idx = Some(file.applied_filters.len() - 1);
                }
                file.search_rx = None;
                file.search_cancel = None;
                just_finished.push(idx);
            }
        }
        // Infos first, errors last: ui_notice is a single slot, so a benign
        // truncation notice posted after an error would bury it.
        for n in truncation_notices {
            self.notify_info(n);
        }
        for e in errors {
            self.notify_error(e);
        }
        for idx in nav_sync_targets {
            self.sync_navigation_matches(idx);
        }
        // Rebuild context view (before/after lines) for each completed search.
        for idx in just_finished {
            let prev_active = self.workspace.tabs.active_tab;
            self.dispatch(Action::SwitchTab { index: idx });
            self.rebuild_search_context();
            if let Some(prev) = prev_active {
                self.dispatch(Action::SwitchTab { index: prev });
            }
        }
    }

    pub(super) fn poll_query(&mut self) {
        let mut errors: Vec<String> = Vec::new();
        for file in &mut self.open_files {
            let mut done = false;
            if let Some(rx) = &file.query_rx {
                while let Ok(msg) = rx.try_recv() {
                    match msg {
                        QueryMsg::Row(row) => {
                            if file.query_columns.is_empty() {
                                file.query_columns = row.columns.clone();
                            }
                            file.query_rows.push(row);
                        }
                        QueryMsg::Audit(audit) => {
                            self.debug_log.info(format!(
                                "DSL audit: rows={}, elapsed={}ms, cancelled={}, dsl=\"{}\"",
                                audit.row_count,
                                audit.elapsed_ms,
                                audit.cancelled,
                                audit.dsl.trim()
                            ));
                            file.query_audit = Some(audit);
                        }
                        QueryMsg::Done {
                            scanned,
                            cancelled,
                            view_model,
                        } => {
                            file.query_scanned = scanned;
                            file.query_running = false;
                            file.query_cancelled = cancelled;
                            file.query_result_view = Some(view_model);
                            self.debug_log.info(format!(
                                "Query done: {} rows, {scanned} lines scanned{}",
                                file.query_rows.len(),
                                if cancelled { " (cancelled)" } else { "" }
                            ));
                            done = true;
                        }
                        QueryMsg::Error(e) => {
                            errors.push(format!("Query error: {e}"));
                            file.query_error = Some(e);
                            file.query_running = false;
                            done = true;
                        }
                    }
                }
            }
            if done {
                file.query_rx = None;
                file.query_cancel = None;
            }
        }
        for e in errors {
            self.notify_error(e);
        }
    }

    pub fn any_indexing(&self) -> bool {
        !self.pending_opens.is_empty()
    }

    pub fn active_search_running(&self) -> bool {
        self.active().map(|f| f.search_running).unwrap_or(false)
    }

    pub fn active_query_running(&self) -> bool {
        self.active().map(|f| f.query_running).unwrap_or(false)
    }

    /// N-10: repaint scheduling must follow work on ANY tab, not just the
    /// visible one. Gating on the active tab let a background search fill
    /// its bounded channel, block the worker on `send`, and sit there until
    /// the user happened to move the mouse — indistinguishable from a hang.
    pub fn any_search_running(&self) -> bool {
        self.open_files.iter().any(|f| f.search_running)
    }

    pub fn any_query_running(&self) -> bool {
        self.open_files.iter().any(|f| f.query_running)
    }
}
