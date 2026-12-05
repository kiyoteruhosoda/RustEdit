//! Highlight patterns, project files and jumping to a line.

use super::*;

impl AppState {
    // ── Highlight patterns (R-8) ─────────────────────────────────────────

    /// Signature of the active highlight patterns, folded into the render
    /// caches' revision keys so an edit repaints instead of serving stale
    /// markup.
    pub fn highlight_signature(&self) -> u64 {
        self.highlight_generation
    }

    pub fn touch_highlight_patterns(&mut self) {
        self.highlight_generation = self.highlight_generation.wrapping_add(1);
    }

    /// Compile the enabled highlight patterns once, for a whole frame.
    /// Patterns that fail to compile are skipped — the editor already
    /// reports them, and a broken regex must not blank the view.
    pub fn compiled_highlights(
        &self,
    ) -> Vec<(u8, rust_log_view::domain::filter_pipeline::CompiledFilter)> {
        use rust_log_view::domain::filter_pipeline::CompiledFilter;
        self.highlight_patterns
            .iter()
            .filter(|p| p.enabled && !p.pattern.trim().is_empty())
            .filter_map(|p| {
                let compiled = if p.regex {
                    CompiledFilter::regex(&p.pattern, p.case_sensitive)
                } else {
                    CompiledFilter::literal(&p.pattern, p.case_sensitive)
                };
                compiled.ok().map(|c| (p.color, c))
            })
            .collect()
    }

    // ── Project files (R-8) ──────────────────────────────────────────────

    /// Load a `.rlvp` project: reopen its log and restore the session state
    /// it carries. Bookmarks are applied once the file finishes indexing.
    ///
    /// Returns the loaded document so the caller can restore the parts of the
    /// session that live outside `AppState` — the search history belongs to
    /// the search panel, and saving it into the project would be pointless if
    /// nothing ever read it back.
    pub fn open_project(
        &mut self,
        path: PathBuf,
        encoding: FileEncoding,
    ) -> Option<rust_log_view::infra::project_file::ProjectDocument> {
        use rust_log_view::infra::project_file::ProjectDocument;
        let doc = match ProjectDocument::load(&path) {
            Ok(doc) => doc,
            Err(e) => {
                self.notify_error(format!("Project open error: {e}"));
                return None;
            }
        };
        if !doc.highlight_patterns.is_empty() {
            self.highlight_patterns = doc.highlight_patterns.clone();
            self.touch_highlight_patterns();
        }
        let Some(source) = doc.resolved_source() else {
            self.notify_error(format!(
                "Project {} names no readable source log — highlights were restored, \
                 but there is nothing to open",
                path.display()
            ));
            return Some(doc);
        };
        // If the log is already open, attach the bookmarks straight away;
        // otherwise queue them for when indexing completes.
        if let Some(idx) = self
            .open_files
            .iter()
            .position(|f| f.domain.log_file.path == source)
        {
            if let Some(file) = self.open_files.get_mut(idx) {
                file.bookmarks = doc.bookmarks.iter().copied().collect();
                file.clamp_bookmarks();
            }
            self.dispatch(Action::SwitchTab { index: idx });
        } else {
            self.pending_projects.push(PendingProjectState {
                path: source.clone(),
                bookmarks: doc.bookmarks.clone(),
            });
            self.request_open_file(source.clone(), encoding);
        }
        self.notify_info(format!(
            "Project loaded: {} ({} bookmarks, {} highlight patterns)",
            path.display(),
            doc.bookmarks.len(),
            doc.highlight_patterns.len()
        ));
        Some(doc)
    }

    /// Snapshot the current session into a project document.
    pub fn project_document(
        &self,
        search_history: Vec<rust_log_view::infra::settings::SearchHistoryEntry>,
    ) -> rust_log_view::infra::project_file::ProjectDocument {
        use rust_log_view::infra::project_file::ProjectDocument;
        let active = self.active();
        ProjectDocument {
            source_file: active.map(|f| f.domain.log_file.path.clone()),
            query_description: active
                .and_then(|f| f.applied_filters.last())
                .map(|f| f.label.clone()),
            bookmarks: active
                .map(|f| f.bookmarks.iter().copied().collect())
                .unwrap_or_default(),
            highlight_patterns: self.highlight_patterns.clone(),
            search_history,
            ..ProjectDocument::default()
        }
    }

    /// Domain action: request navigation to a specific line in the active file.
    /// The actual viewport alignment is resolved by the current LogView strategy.
    pub fn request_jump_to_line(&mut self, line_no: u64) {
        if let Some(active) = self.active_mut() {
            if let Some(normalized) =
                Self::normalize_line_target(active.domain.log_file.total_lines(), line_no)
            {
                active.ui.focus_line(normalized, ActiveView::LogView);
                active.navigation.push_history(normalized);
                active.navigation.sync_cursor_to_line(normalized);
            } else {
                active.ui.clear_scroll();
            }
        }
    }

    pub fn sync_navigation_matches(&mut self, tab_idx: usize) {
        if let Some(file) = self.open_files.get_mut(tab_idx) {
            file.navigation.matches = file
                .search_matches
                .iter()
                .map(|m| m.line_number())
                .collect();
            file.navigation.cursor = file
                .ui
                .selected_line
                .and_then(|ln| file.navigation.matches.iter().position(|&line| line == ln));
            if file.navigation.cursor.is_none() {
                file.navigation.cursor = (!file.navigation.matches.is_empty()).then_some(0);
            }
        }
    }
}
