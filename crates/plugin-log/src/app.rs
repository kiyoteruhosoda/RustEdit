use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use crossbeam_channel::Receiver;
use eframe::egui;

use rust_log_view::{
    application::{
        ApplyInMemoryFilterEffect, CommandBus, CommandBusError, CommandDispatchResult,
        CommandEffect, CommandRequest, DslExecutionAuditLog, ResultViewModel, StartDslEffect,
        StartSearchEffect,
    },
    domain::{filter_pipeline::AppliedFilter, schema::LogSchema},
    infra::{
        log_file::{FileChange, LogFile},
        physical_plan::FileDslRunner,
        search_engine::CancelHandle,
    },
    render::{byte_renderer::DefaultRenderer, render_span::RenderConfig},
    types::{ContextConfig, DecoderPolicy, ExtractionResult, FileEncoding, QueryRow, SearchMatch},
};

mod messages;
mod view_settings;

pub use messages::*;
pub use view_settings::*;

mod background;
mod commands;
mod files;
mod project;

/// How often an open file's metadata is checked for growth (R-1).
///
/// Chosen so `tail -f` feels immediate without turning every idle frame into
/// a syscall storm on a workspace with many tabs.
const FILE_CHANGE_POLL: std::time::Duration = std::time::Duration::from_millis(500);

/// How many streamed results a worker sends before nudging the UI (N-10).
/// Small enough that the bounded channel never sits full, large enough that
/// the wake itself is not the bottleneck.
const WAKE_EVERY_N_MESSAGES: u32 = 64;

pub use crate::ui::workspace_controller::{
    Action, NavigationState, ViewMode, WorkspaceController, WorkspaceState,
};

pub trait HiddenByteNavigationPort {
    fn next_hidden_byte_line(&self, from_line: Option<u64>) -> Option<u64>;
}

impl HiddenByteNavigationPort for OpenFile {
    fn next_hidden_byte_line(&self, from_line: Option<u64>) -> Option<u64> {
        let start = from_line.unwrap_or(0);
        self.query_rows
            .iter()
            .filter(|row| row.line_number() > start)
            .find(|row| {
                row.render_metadata.has_non_printable() || row.render_metadata.has_invalid_bytes
            })
            .map(|row| row.line_number())
    }
}

// ── Pending file open (still indexing) ───────────────────────────────────────

pub struct PendingOpen {
    pub path: PathBuf,
    pub progress: f32,
    pub rx: Receiver<IndexMsg>,
    pub mode: PendingOpenMode,
}

pub enum PendingOpenMode {
    NewTab,
    /// Replace the tab identified by `target_tab_id` when indexing finishes.
    /// Targeting "whatever tab is active at completion time" clobbered a
    /// DIFFERENT file whenever the user switched tabs while the re-index
    /// was running (N-4) — the requesting tab must be recorded up front.
    ReplaceTab {
        target_tab_id: u64,
        snapshot: ActiveFileSnapshot,
    },
}

pub struct ActiveFileSnapshot {
    pub view: ActiveView,
    pub selected_line: Option<u64>,
    pub scroll_to_line: Option<u64>,
    pub schema: Option<LogSchema>,
    pub decoder_policy: Option<DecoderPolicy>,
}

// ── Per-file open state ──────────────────────────────────────────────────────

pub struct OpenFileDomainState {
    pub log_file: LogFile,
}

pub struct OpenFileUiProjection {
    pub selected_encoding: FileEncoding,
    pub view: ActiveView,
    pub selected_line: Option<u64>,
    pub scroll_to_line: Option<u64>,
}

impl OpenFileUiProjection {
    /// Move focus to `line_no` in the given view: select it, request scroll,
    /// and switch the view. Used by jump / find-next / navigation actions.
    pub fn focus_line(&mut self, line_no: u64, view: ActiveView) {
        self.selected_line = Some(line_no);
        self.scroll_to_line = Some(line_no);
        self.view = view;
    }

    pub fn show_in(&mut self, view: ActiveView) {
        self.view = view;
    }

    pub fn clear_scroll(&mut self) {
        self.scroll_to_line = None;
    }
}

/// Per-tab state for an opened file. Search/DSL all live here.
#[expect(clippy::struct_excessive_bools, reason = "legacy")]
pub struct OpenFile {
    /// Stable identity for this tab, unique for the lifetime of the app.
    /// Unlike the tab *index*, it never shifts when other tabs close, so
    /// per-tab caches keyed by it can never bleed across files (P0-4).
    pub tab_id: u64,
    pub domain: OpenFileDomainState,
    pub ui: OpenFileUiProjection,
    pub decode_refresh_nonce: u64,
    pub navigation: NavigationState,

    // Search
    /// Bumped whenever the SET of search results / highlight targets changes
    /// for a reason other than streaming appends (new search, filter apply /
    /// undo / reorder / clear, highlight-target switch). Render caches fold
    /// this into their revision so two different queries with the SAME match
    /// count still invalidate stale highlights (N-15).
    pub search_generation: u64,
    /// Shared (`Arc`) so committing a snapshot into `search_history` is a
    /// refcount bump, not a full clone of the capped result set. Streaming
    /// appends go through `Arc::make_mut`, which never copies while the
    /// search is running (the Arc is unique until completion commits it).
    pub search_matches: Arc<Vec<SearchMatch>>,
    /// Snapshots of search results to support filter-within-results (incremental).
    pub search_history: Vec<Arc<Vec<SearchMatch>>>,
    /// Ordered filter pipeline currently applied to `search_matches`.
    pub applied_filters: Vec<AppliedFilter>,
    /// Index of the currently selected filter in the pipeline (for highlighting).
    pub active_filter_idx: Option<usize>,
    /// Pending initial filter awaiting fresh-search completion.
    pub pending_initial_filter: Option<AppliedFilter>,
    pub search_scanned: u64,
    pub search_running: bool,
    pub search_cancelled: bool,
    /// True when the last search hit the engine's match cap — the result
    /// list is incomplete (item 12).
    pub search_truncated: bool,
    pub search_rx: Option<Receiver<SearchMsg>>,
    pub search_cancel: Option<CancelHandle>,
    /// Context-expanded result of the most recent search (when before/after > 0).
    pub search_context: Option<ExtractionResult>,

    // Query (DSL)
    pub query_rx: Option<Receiver<QueryMsg>>,
    pub query_cancel: Option<CancelHandle>,
    pub query_running: bool,
    pub query_rows: Vec<QueryRow>,
    pub query_columns: Vec<String>,
    pub query_scanned: u64,
    pub query_cancelled: bool,
    pub query_error: Option<String>,
    pub query_result_view: Option<ResultViewModel>,
    pub query_audit: Option<DslExecutionAuditLog>,

    /// Schema applied to this file. When `Some`, the Table view decodes
    /// each line into typed columns; when `None`, the file is treated as
    /// raw text and the Table view shows only `lineNo` + `raw`.
    pub schema: Option<LogSchema>,
    /// Decoder policy for *this file* (delimited / json-lines / raw). May
    /// override the global default; populated from a schema's "format"
    /// field when one is loaded.
    pub decoder_policy: Option<DecoderPolicy>,
    /// Last decode error encountered while rendering the Table view, if any.
    pub table_error: Option<String>,
    /// Per-column UI state for the Table view (widths + visibility),
    /// rebuilt by `table_panel::sync_columns` when the schema changes.
    pub table_columns: Vec<TableColumnState>,
    /// Currently selected rectangle in the Table view, if any. Indices
    /// are 0-based: rows are line indices (line_no - 1), columns are
    /// indices into `table_columns` (NOT visible-only).
    pub table_selection: Option<TableSelection>,
    /// Which rows the Table view enumerates (R-4).
    pub table_source: TableSource,
    pub hidden_byte_diagnostics: HiddenByteDiagnostics,
    pub render_cache: TabRenderCache,

    // Reload / follow (R-1)
    /// When true the tab re-indexes appended data automatically and keeps
    /// the viewport pinned to the end (`tail -f`).
    pub follow_tail: bool,
    /// Set when the file changed on disk but the user has not reloaded.
    /// Surfaced in the status bar so a stale view is never silent.
    pub reload_pending: bool,
    pub reload_running: bool,
    /// 0.0..=1.0 while a full re-index runs; meaningless otherwise.
    pub reload_progress: f32,
    pub reload_rx: Option<Receiver<ReloadMsg>>,
    /// Last time this tab's file metadata was polled.
    pub last_change_check: Option<std::time::Instant>,
    /// Follow mode pauses while the user is reading further up; the log view
    /// sets this when the viewport is not at the bottom.
    pub follow_paused: bool,

    /// Bookmarked line numbers for this tab (R-8), ascending. A `BTreeSet`
    /// so the list panel and "next / previous bookmark" get file order for
    /// free and a line can never be marked twice.
    pub bookmarks: std::collections::BTreeSet<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderCachePolicy {
    pub max_line_vm_entries: usize,
    pub max_highlight_entries: usize,
}

impl Default for RenderCachePolicy {
    fn default() -> Self {
        Self {
            max_line_vm_entries: 2_048,
            max_highlight_entries: 4_096,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct TabRenderCache {
    pub policy: RenderCachePolicy,
}

/// One Table-view column's display state. Persists across frames so that
/// drag-resize and Hide/Show toggles take effect on subsequent renders.
#[derive(Clone, Debug)]
pub struct TableColumnState {
    pub name: String,
    pub ty: &'static str,
    pub width: f32,
    pub visible: bool,
}

/// Rectangular selection in the Table view. `r0..=r1` and `c0..=c1` are
/// always normalized so `r0 <= r1` and `c0 <= c1`. The whole-table /
/// whole-row / whole-column gestures all collapse into rectangles
/// (whole row = c0..c_max, whole column = r0..r_max, all = both).
#[derive(Clone, Copy, Debug)]
pub struct TableSelection {
    pub r0: usize,
    pub r1: usize,
    pub c0: usize,
    pub c1: usize,
}

impl TableSelection {
    pub fn single(row: usize, col: usize) -> Self {
        Self {
            r0: row,
            r1: row,
            c0: col,
            c1: col,
        }
    }
    pub fn row(row: usize, col_max: usize) -> Self {
        Self {
            r0: row,
            r1: row,
            c0: 0,
            c1: col_max,
        }
    }
    pub fn column(col: usize, row_max: usize) -> Self {
        Self {
            r0: 0,
            r1: row_max,
            c0: col,
            c1: col,
        }
    }
    pub fn all(row_max: usize, col_max: usize) -> Self {
        Self {
            r0: 0,
            r1: row_max,
            c0: 0,
            c1: col_max,
        }
    }
    pub fn contains(&self, row: usize, col: usize) -> bool {
        (self.r0..=self.r1).contains(&row) && (self.c0..=self.c1).contains(&col)
    }
    /// Build the selection from an `anchor` and an `extend` corner.
    pub fn from_corners(anchor: (usize, usize), extend: (usize, usize)) -> Self {
        let (ar, ac) = anchor;
        let (er, ec) = extend;
        Self {
            r0: ar.min(er),
            r1: ar.max(er),
            c0: ac.min(ec),
            c1: ac.max(ec),
        }
    }
}

impl OpenFile {
    pub fn new(log_file: LogFile, tab_id: u64) -> Self {
        let selected_encoding = log_file.encoding;
        Self {
            tab_id,
            domain: OpenFileDomainState { log_file },
            ui: OpenFileUiProjection {
                selected_encoding,
                view: ActiveView::LogView,
                selected_line: None,
                scroll_to_line: None,
            },
            decode_refresh_nonce: 0,
            navigation: NavigationState::default(),

            search_generation: 0,
            search_matches: Arc::new(Vec::new()),
            search_history: Vec::new(),
            applied_filters: Vec::new(),
            active_filter_idx: None,
            pending_initial_filter: None,
            search_scanned: 0,
            search_running: false,
            search_cancelled: false,
            search_truncated: false,
            search_rx: None,
            search_cancel: None,
            search_context: None,

            query_rx: None,
            query_cancel: None,
            query_running: false,
            query_rows: Vec::new(),
            query_columns: Vec::new(),
            query_scanned: 0,
            query_cancelled: false,
            query_error: None,
            query_result_view: None,
            query_audit: None,

            schema: None,
            decoder_policy: None,
            table_error: None,
            table_columns: Vec::new(),
            table_selection: None,
            table_source: TableSource::default(),
            hidden_byte_diagnostics: HiddenByteDiagnostics::default(),
            render_cache: TabRenderCache::default(),

            follow_tail: false,
            reload_pending: false,
            reload_running: false,
            reload_progress: 0.0,
            reload_rx: None,
            last_change_check: None,
            follow_paused: false,

            bookmarks: std::collections::BTreeSet::new(),
        }
    }

    /// Mark / unmark `line_no` (R-8). Returns the new state.
    pub fn toggle_bookmark(&mut self, line_no: u64) -> bool {
        if self.bookmarks.remove(&line_no) {
            false
        } else {
            self.bookmarks.insert(line_no);
            true
        }
    }

    /// The next bookmark after `from`, wrapping to the first one.
    pub fn next_bookmark(&self, from: Option<u64>) -> Option<u64> {
        next_bookmark_in(&self.bookmarks, from)
    }

    /// The previous bookmark before `from`, wrapping to the last one.
    pub fn prev_bookmark(&self, from: Option<u64>) -> Option<u64> {
        prev_bookmark_in(&self.bookmarks, from)
    }

    /// Drop bookmarks past the end of the file — a reload may have
    /// truncated it, and a mark on a line that no longer exists can only
    /// jump nowhere.
    pub fn clamp_bookmarks(&mut self) {
        let total = self.domain.log_file.total_lines();
        self.bookmarks.retain(|&ln| ln <= total);
    }

    pub fn cancel_search(&self) {
        if let Some(handle) = &self.search_cancel {
            handle.cancel();
        }
    }

    pub fn cancel_query(&self) {
        if let Some(handle) = &self.query_cancel {
            handle.cancel();
        }
    }

    /// Reset search results, pipeline and baseline to an empty state and
    /// bump `search_generation` so render caches invalidate. The single
    /// home for this sequence — search start, DSL start and "Clear
    /// results" all go through here.
    ///
    /// INVARIANT: `search_matches` must be replaced with a FRESH Arc,
    /// never cleared via `Arc::make_mut(..).clear()` — the old Vec may
    /// still be shared with `search_history`, and `make_mut` on a shared
    /// Arc deep-copies the entire capped result set (up to a million
    /// matches) before the clear.
    pub fn reset_search_results(&mut self) {
        self.search_generation = self.search_generation.wrapping_add(1);
        self.search_matches = Arc::new(Vec::new());
        self.search_history.clear();
        self.applied_filters.clear();
        self.active_filter_idx = None;
    }
}

// ── Bookmark navigation (R-8) ────────────────────────────────────────────────
//
// Free functions over the set so the wrap-around behaviour is testable
// without an indexed file behind an `OpenFile`.

/// First bookmark strictly after `from`, wrapping to the first one when
/// `from` is at or past the last mark. `None` only when there are no marks.
pub fn next_bookmark_in(
    bookmarks: &std::collections::BTreeSet<u64>,
    from: Option<u64>,
) -> Option<u64> {
    let from = from.unwrap_or(0);
    bookmarks
        .range((std::ops::Bound::Excluded(from), std::ops::Bound::Unbounded))
        .next()
        .copied()
        .or_else(|| bookmarks.iter().next().copied())
}

/// Last bookmark strictly before `from`, wrapping to the last one.
pub fn prev_bookmark_in(
    bookmarks: &std::collections::BTreeSet<u64>,
    from: Option<u64>,
) -> Option<u64> {
    match from {
        Some(from) => bookmarks
            .range(..from)
            .next_back()
            .copied()
            .or_else(|| bookmarks.iter().next_back().copied()),
        None => bookmarks.iter().next_back().copied(),
    }
}

// ── User-visible notices ─────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiNoticeLevel {
    Info,
    Error,
}

/// A message the USER must see (failed search, bad regex, export error…).
/// The Debug Window is opt-in developer tooling — errors that only land
/// there look like "the button did nothing" (U-1). The latest notice is
/// rendered in the status bar until dismissed or replaced.
#[derive(Clone, Debug)]
pub struct UiNotice {
    pub level: UiNoticeLevel,
    pub message: String,
}

// ── Main application state ───────────────────────────────────────────────────

/// A project's per-tab state, waiting for its file to finish indexing.
///
/// Opening a `.rlvp` starts an ordinary background index of the source log;
/// the bookmarks can only be attached once that tab exists (R-8).
pub struct PendingProjectState {
    pub path: PathBuf,
    pub bookmarks: Vec<u64>,
}

pub struct AppState {
    pub debug_log: DebugLog,
    pub render_config: RenderConfig,
    pub view_settings: ViewSettings,
    /// Window-level appearance: font size, theme, wrap width (R-8).
    pub appearance: AppearanceSettings,
    /// User-defined highlight patterns, applied to every view (R-8).
    pub highlight_patterns: Vec<rust_log_view::infra::settings::HighlightPatternDto>,
    /// Bumped whenever `highlight_patterns` changes so render caches drop
    /// their tokens — the pattern set is an input to every line's markup.
    pub highlight_generation: u64,
    /// Project state awaiting the indexing of its source log.
    pub pending_projects: Vec<PendingProjectState>,
    #[allow(dead_code)]
    pub renderer: DefaultRenderer,

    // Open files (tabs) and the in-progress opens
    pub open_files: Vec<OpenFile>,
    pub active_file: Option<usize>,
    pub pending_opens: Vec<PendingOpen>,
    pub workspace: WorkspaceState,
    /// Monotonic source for `OpenFile::tab_id`.
    next_tab_id: u64,

    // Global UI state
    pub show_debug_window: bool,
    /// Whether the Table view's "Columns…" visibility dialog is open.
    /// Lives here (not in a frame-local) so the window persists across
    /// frames until the user closes it (P0-5).
    pub table_cols_popup_open: bool,
    /// Detail window content (line_no, full_content). Populated by the
    /// "Open Detail" context-menu action from any panel; rendered centrally.
    pub detail_window: Option<(u64, String)>,
    pub line_display_mode: LineDisplayMode,
    pub new_ui_enabled: bool,

    /// Context window config kept here so `rebuild_search_context` can read
    /// it without needing access to `LogSelectionPolicyView` (which lives on the app frame).
    pub search_context_config: ContextConfig,

    /// Latest user-facing notice, shown in the status bar (U-1).
    pub ui_notice: Option<UiNotice>,

    /// GUI schema editor dialog state (R-3).
    pub schema_editor: crate::ui::schema_panel::SchemaEditorState,

    /// Handle background workers use to wake the UI thread (N-10).
    ///
    /// Worker → UI channels are bounded so a runaway result set cannot eat
    /// all memory, which means a worker DOES block once the buffer fills.
    /// That is only safe if the UI is guaranteed to keep draining, so every
    /// worker nudges egui after it sends. Without this, a search started on
    /// a background tab stalled until the user generated an input event.
    pub repaint: UiWaker,
}

/// Thread-safe "please repaint" signal handed to background workers.
#[derive(Clone, Default)]
pub struct UiWaker {
    ctx: Option<egui::Context>,
}

impl UiWaker {
    pub fn for_context(ctx: egui::Context) -> Self {
        Self { ctx: Some(ctx) }
    }

    pub fn wake(&self) {
        if let Some(ctx) = &self.ctx {
            ctx.request_repaint();
        }
    }
}

impl AppState {
    fn normalize_line_target(max_line: u64, line_no: u64) -> Option<u64> {
        if (1..=max_line).contains(&line_no) {
            Some(line_no)
        } else {
            None
        }
    }

    pub fn new() -> Self {
        Self {
            debug_log: DebugLog::new(200),
            render_config: RenderConfig::default(),
            view_settings: ViewSettings {
                show_non_printable: true,
                ..ViewSettings::default()
            },
            appearance: AppearanceSettings::default(),
            highlight_patterns: Vec::new(),
            highlight_generation: 0,
            pending_projects: Vec::new(),
            renderer: DefaultRenderer,

            open_files: Vec::new(),
            active_file: None,
            pending_opens: Vec::new(),
            workspace: WorkspaceState::default(),
            next_tab_id: 0,

            show_debug_window: false,
            table_cols_popup_open: false,
            detail_window: None,
            line_display_mode: LineDisplayMode::NoWrap,
            new_ui_enabled: true,

            search_context_config: ContextConfig {
                before: 0,
                after: 0,
            },

            ui_notice: None,
            schema_editor: Default::default(),
            repaint: UiWaker::default(),
        }
    }

    /// Surface an error to the user (status bar) AND the debug log.
    pub fn notify_error(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.debug_log.error(message.clone());
        self.ui_notice = Some(UiNotice {
            level: UiNoticeLevel::Error,
            message,
        });
    }

    /// Surface a confirmation to the user (status bar) AND the debug log.
    pub fn notify_info(&mut self, message: impl Into<String>) {
        let message = message.into();
        self.debug_log.info(message.clone());
        self.ui_notice = Some(UiNotice {
            level: UiNoticeLevel::Info,
            message,
        });
    }

    pub fn active(&self) -> Option<&OpenFile> {
        self.workspace
            .tabs
            .active_tab
            .and_then(|i| self.open_files.get(i))
    }

    pub fn active_mut(&mut self) -> Option<&mut OpenFile> {
        let idx = self.workspace.tabs.active_tab?;
        self.open_files.get_mut(idx)
    }

    pub fn recompute_active_filters(&mut self) {
        let Some(file) = self.active_mut() else {
            return;
        };
        let Some(baseline) = file.search_history.first() else {
            return;
        };
        // Compile every stage once (S-5) and evaluate by reference, cloning
        // ONLY the surviving matches — cloning the whole baseline first just
        // to retain() most of it away copied up to the full capped result
        // set (hundreds of MB) per filter change.
        let all_in_memory = file
            .applied_filters
            .iter()
            .all(|f| f.stage.supports_in_memory_match());
        let next: Vec<SearchMatch> = if all_in_memory {
            let compiled: Vec<_> = file
                .applied_filters
                .iter()
                .map(|f| f.stage.compile())
                .collect();
            baseline
                .iter()
                .filter(|m| compiled.iter().all(|c| c.matches(&m.line_content)))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        file.search_matches = Arc::new(next);
        file.search_generation = file.search_generation.wrapping_add(1);
        // Otherwise Next / Previous and the "Match m of n" count keep walking
        // the hits from before the filter changed.
        if let Some(idx) = self.active_file {
            self.sync_navigation_matches(idx);
        }
    }
}

fn derive_decoder_policy(
    schema: Option<&LogSchema>,
    file_override: Option<DecoderPolicy>,
) -> DecoderPolicy {
    if let Some(p) = file_override {
        return p;
    }
    match schema.map(|s| s.format.as_str()) {
        Some("delimited") => DecoderPolicy::Delimited,
        Some("jsonl") | Some("json-lines") | Some("jsonlines") => DecoderPolicy::JsonLines,
        _ => DecoderPolicy::Raw,
    }
}

/// Description used as the context-extraction label for the active file's
/// most recent filter. Falls back to a generic label when no filter is
/// set so saved exports always carry something readable.
fn describe_active_filter(state: &AppState) -> String {
    state
        .active()
        .and_then(|f| f.applied_filters.last())
        .map(|f| f.label.clone())
        .unwrap_or_else(|| "search results".to_string())
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
