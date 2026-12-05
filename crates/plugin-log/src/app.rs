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

/// How often an open file's metadata is checked for growth (R-1).
///
/// Chosen so `tail -f` feels immediate without turning every idle frame into
/// a syscall storm on a workspace with many tabs.
const FILE_CHANGE_POLL: std::time::Duration = std::time::Duration::from_millis(500);

/// How many streamed results a worker sends before nudging the UI (N-10).
/// Small enough that the bounded channel never sits full, large enough that
/// the wake itself is not the bottleneck.
const WAKE_EVERY_N_MESSAGES: u32 = 64;

#[derive(Clone, Debug, Default)]
pub struct HiddenByteDiagnostics {
    pub line_no: Option<u64>,
    pub config_signature: u64,
    pub hidden_count: usize,
}

// ── Debug log ─────────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub enum LogLevel {
    Info,
    #[allow(dead_code)]
    Debug,
    #[allow(dead_code)]
    Warn,
    Error,
}

impl std::fmt::Display for LogLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Info => write!(f, "INFO"),
            Self::Debug => write!(f, "DEBUG"),
            Self::Warn => write!(f, "WARN"),
            Self::Error => write!(f, "ERROR"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct DebugEntry {
    pub level: LogLevel,
    pub message: String,
    #[allow(dead_code)]
    pub timestamp: std::time::Instant,
}

pub struct DebugLog {
    entries: VecDeque<DebugEntry>,
    capacity: usize,
}

impl DebugLog {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    pub fn push(&mut self, level: LogLevel, message: impl Into<String>) {
        if self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(DebugEntry {
            level,
            message: message.into(),
            timestamp: std::time::Instant::now(),
        });
    }

    pub fn info(&mut self, msg: impl Into<String>) {
        self.push(LogLevel::Info, msg);
    }
    #[allow(dead_code)]
    pub fn debug(&mut self, msg: impl Into<String>) {
        self.push(LogLevel::Debug, msg);
    }
    #[allow(dead_code)]
    pub fn warn(&mut self, msg: impl Into<String>) {
        self.push(LogLevel::Warn, msg);
    }
    pub fn error(&mut self, msg: impl Into<String>) {
        self.push(LogLevel::Error, msg);
    }

    pub fn entries(&self) -> &VecDeque<DebugEntry> {
        &self.entries
    }
}

// ── Background task messages ──────────────────────────────────────────────────

pub enum IndexMsg {
    Progress { bytes: u64, total: u64 },
    Done(Box<LogFile>),
    Error(String),
}

pub enum SearchMsg {
    Match(SearchMatch),
    Done {
        scanned: u64,
        cancelled: bool,
        truncated: bool,
    },
    Error(String),
}

/// Outcome of a background reload / tail scan (R-1).
pub enum ReloadMsg {
    Progress {
        bytes: u64,
        total: u64,
    },
    /// Full rebuild finished — replace the whole index.
    Rebuilt(Box<rust_log_view::types::LineIndex>),
    /// Append-only growth — splice the scanned tail on.
    Tail(Box<rust_log_view::infra::index_builder::IndexTail>),
    Error(String),
}

pub enum QueryMsg {
    Row(QueryRow),
    Audit(DslExecutionAuditLog),
    Done {
        scanned: u64,
        cancelled: bool,
        view_model: ResultViewModel,
    },
    Error(String),
}

// ── Per-file view selection ──────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ActiveView {
    LogView,
    SearchResults,
    /// Table view: schema-aware columnar rendering of decoded fields.
    Table,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineDisplayMode {
    Wrapped,
    NoWrap,
}

/// Which rows the Table view shows (R-4).
///
/// The table used to enumerate the whole file unconditionally, so switching
/// to it after a search or a DSL query threw the result away.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TableSource {
    #[default]
    AllLines,
    SearchResults,
    DslRows,
}

impl TableSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::AllLines => "All lines",
            Self::SearchResults => "Search results",
            Self::DslRows => "DSL results",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BadgeDensity {
    #[default]
    AlwaysVisible,
    FocusedLineEmphasis,
    Minimal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BadgePalette {
    #[default]
    Adaptive,
    Warm,
    Cool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ViewSettings {
    pub show_non_printable: bool,
    pub badge_density: BadgeDensity,
    pub badge_palette: BadgePalette,
}

/// Which colour scheme the window uses (R-8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ThemeMode {
    /// Follow the desktop's light / dark setting.
    #[default]
    System,
    Dark,
    Light,
}

impl ThemeMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Dark => "Dark",
            Self::Light => "Light",
        }
    }

    pub fn all() -> &'static [ThemeMode] {
        &[Self::System, Self::Dark, Self::Light]
    }
}

/// Font size, theme and wrap width (R-8). Separate from [`ViewSettings`]
/// because these describe the WINDOW rather than how a log line is
/// visualized — they are applied to the egui context, not to a line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AppearanceSettings {
    pub font_size: f32,
    pub theme: ThemeMode,
    /// Wrap width in monospace columns for Wrapped display mode. `0` means
    /// "wrap at the panel edge", the behaviour before this setting existed.
    pub wrap_columns: u32,
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            font_size: rust_log_view::infra::settings::DEFAULT_FONT_SIZE,
            theme: ThemeMode::default(),
            wrap_columns: 0,
        }
    }
}

// Workspace-level UI state and Action interpretation live in
// `ui::workspace_controller`. They are re-exported here so other modules
// can keep referencing `crate::app::Action` / `crate::app::ViewMode` etc.
// without knowing the controller exists.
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

    fn apply_effect(&mut self, effect: CommandEffect) {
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
    fn start_search_job(&mut self, effect: StartSearchEffect) {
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
    fn start_dsl_job(&mut self, effect: StartDslEffect) {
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
    fn apply_in_memory_filter(&mut self, effect: ApplyInMemoryFilterEffect) {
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

    fn clear_filter_pipeline_internal(&mut self) {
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

    fn undo_filter_pipeline_internal(&mut self) {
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

    fn alloc_tab_id(&mut self) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        id
    }

    fn cache_db_path() -> std::path::PathBuf {
        let base = std::env::var("APPDATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| {
                std::env::var("HOME")
                    .ok()
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| std::path::PathBuf::from("."))
                    .join(".local")
                    .join("share")
            });
        base.join("RustLogView").join("logview.db")
    }
    pub fn request_open_file(
        &mut self,
        path: std::path::PathBuf,
        encoding: rust_log_view::types::FileEncoding,
    ) {
        if self
            .open_files
            .iter()
            .any(|f| f.domain.log_file.path == path)
        {
            if let Some(idx) = self
                .open_files
                .iter()
                .position(|f| f.domain.log_file.path == path)
            {
                self.dispatch(Action::SwitchTab { index: idx });
            }
            return;
        }
        if self.pending_opens.iter().any(|p| p.path == path) {
            return;
        }
        let file_size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        self.debug_log.info(format!(
            "Opening: {} ({:.1} MB)",
            path.display(),
            file_size as f64 / 1_048_576.0
        ));
        let (tx, rx) = crossbeam_channel::bounded::<IndexMsg>(64);
        self.pending_opens.push(PendingOpen {
            path: path.clone(),
            progress: 0.0,
            rx,
            mode: PendingOpenMode::NewTab,
        });
        let cache_path = Self::cache_db_path();
        let waker = self.repaint.clone();
        std::thread::spawn(move || {
            let cache =
                match rust_log_view::infra::cache::sqlite_cache::SqliteCache::new(cache_path) {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = tx.send(IndexMsg::Error(e.to_string()));
                        waker.wake();
                        return;
                    }
                };
            let tx2 = tx.clone();
            let result = rust_log_view::infra::log_file::LogFile::open(
                &path,
                Some(encoding),
                &cache,
                |bytes| {
                    let _ = tx2.send(IndexMsg::Progress {
                        bytes,
                        total: file_size,
                    });
                },
            );
            match result {
                Ok(log) => {
                    let _ = tx.send(IndexMsg::Done(Box::new(log)));
                }
                Err(e) => {
                    let _ = tx.send(IndexMsg::Error(e.to_string()));
                }
            }
            waker.wake();
        });
    }
    pub fn close_file(&mut self, idx: usize) {
        if idx >= self.open_files.len() {
            return;
        }
        // Cancel any in-flight work for this tab
        let file = &self.open_files[idx];
        file.cancel_search();
        file.cancel_query();
        self.open_files.remove(idx);

        match self.active_file {
            Some(active) if active == idx => {
                self.active_file = if self.open_files.is_empty() {
                    None
                } else {
                    Some(idx.min(self.open_files.len() - 1))
                };
                self.workspace.tabs.active_tab = self.active_file;
            }
            Some(active) if active > idx => {
                self.active_file = Some(active - 1);
                self.workspace.tabs.active_tab = self.active_file;
            }
            _ => {}
        }
    }

    pub fn change_active_encoding(&mut self, encoding: rust_log_view::types::FileEncoding) {
        let Some(idx) = self.active_file else {
            return;
        };
        let (target_tab_id, path, view, selected_line, scroll_to_line, schema, decoder_policy) = {
            let Some(current) = self.open_files.get(idx) else {
                return;
            };
            (
                current.tab_id,
                current.domain.log_file.path.clone(),
                current.ui.view,
                current.ui.selected_line,
                current.ui.scroll_to_line,
                current.schema.clone(),
                current.decoder_policy,
            )
        };
        // Re-entrancy guard (N-4): rapid encoding changes on the same tab
        // would race their completions; `open_file` has the equivalent
        // guard via its path check.
        if self.pending_opens.iter().any(|p| {
            matches!(&p.mode, PendingOpenMode::ReplaceTab { target_tab_id: t, .. } if *t == target_tab_id)
        }) {
            // Must be user-visible (U-1): a silently dropped selection looks
            // like the encoding menu did nothing.
            self.notify_error(format!(
                "Encoding change ignored — re-indexing of {} is still running; \
                 pick the encoding again once it finishes",
                path.display()
            ));
            return;
        }
        let file_size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);

        let (tx, rx) = crossbeam_channel::bounded::<IndexMsg>(64);
        self.pending_opens.push(PendingOpen {
            path: path.clone(),
            progress: 0.0,
            rx,
            mode: PendingOpenMode::ReplaceTab {
                target_tab_id,
                snapshot: ActiveFileSnapshot {
                    view,
                    selected_line,
                    scroll_to_line,
                    schema,
                    decoder_policy,
                },
            },
        });

        let cache_path = Self::cache_db_path();
        let waker = self.repaint.clone();
        std::thread::spawn(move || {
            let cache =
                match rust_log_view::infra::cache::sqlite_cache::SqliteCache::new(cache_path) {
                    Ok(cache) => cache,
                    Err(e) => {
                        let _ = tx.send(IndexMsg::Error(e.to_string()));
                        waker.wake();
                        return;
                    }
                };

            let tx2 = tx.clone();
            let result = rust_log_view::infra::log_file::LogFile::open(
                &path,
                Some(encoding),
                &cache,
                |bytes| {
                    let _ = tx2.send(IndexMsg::Progress {
                        bytes,
                        total: file_size,
                    });
                },
            );

            match result {
                Ok(log) => {
                    let _ = tx.send(IndexMsg::Done(Box::new(log)));
                }
                Err(e) => {
                    let _ = tx.send(IndexMsg::Error(e.to_string()));
                }
            }
            waker.wake();
        });
    }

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
    fn poll_file_changes(&mut self) {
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
    fn poll_reload(&mut self) {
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
    fn poll_index(&mut self) {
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

    fn poll_search(&mut self) {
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

    fn poll_query(&mut self) {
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
mod tests {
    use super::*;
    use rust_log_view::infra::settings::HighlightPatternDto;
    use std::collections::BTreeSet;

    fn marks(values: &[u64]) -> BTreeSet<u64> {
        values.iter().copied().collect()
    }

    #[test]
    fn next_bookmark_walks_forward_then_wraps() {
        let set = marks(&[3, 10, 42]);
        assert_eq!(next_bookmark_in(&set, None), Some(3));
        assert_eq!(next_bookmark_in(&set, Some(3)), Some(10));
        assert_eq!(next_bookmark_in(&set, Some(11)), Some(42));
        // Past the last mark → back to the first, not "no more bookmarks".
        assert_eq!(next_bookmark_in(&set, Some(42)), Some(3));
        assert_eq!(next_bookmark_in(&set, Some(9999)), Some(3));
    }

    #[test]
    fn prev_bookmark_walks_backward_then_wraps() {
        let set = marks(&[3, 10, 42]);
        assert_eq!(prev_bookmark_in(&set, None), Some(42));
        assert_eq!(prev_bookmark_in(&set, Some(42)), Some(10));
        assert_eq!(prev_bookmark_in(&set, Some(4)), Some(3));
        assert_eq!(prev_bookmark_in(&set, Some(3)), Some(42));
    }

    #[test]
    fn bookmark_navigation_on_an_empty_set_goes_nowhere() {
        let set = BTreeSet::new();
        assert_eq!(next_bookmark_in(&set, Some(5)), None);
        assert_eq!(prev_bookmark_in(&set, Some(5)), None);
    }

    #[test]
    fn compiled_highlights_skip_disabled_empty_and_broken_patterns() {
        let mut state = AppState::new();
        state.highlight_patterns = vec![
            HighlightPatternDto {
                pattern: "ERROR".into(),
                color: 1,
                ..HighlightPatternDto::default()
            },
            HighlightPatternDto {
                pattern: "WARN".into(),
                enabled: false,
                ..HighlightPatternDto::default()
            },
            HighlightPatternDto {
                pattern: "   ".into(),
                ..HighlightPatternDto::default()
            },
            HighlightPatternDto {
                pattern: "(unclosed".into(),
                regex: true,
                ..HighlightPatternDto::default()
            },
        ];
        let compiled = state.compiled_highlights();
        assert_eq!(compiled.len(), 1, "only the one usable pattern survives");
        assert_eq!(compiled[0].0, 1);
        assert!(compiled[0].1.matches("an ERROR line"));
    }

    #[test]
    fn editing_highlight_patterns_bumps_the_render_signature() {
        // Without this the cached tokens would keep the old colours.
        let mut state = AppState::new();
        let before = state.highlight_signature();
        state.touch_highlight_patterns();
        assert_ne!(state.highlight_signature(), before);
    }

    #[test]
    fn a_project_document_without_a_source_reports_the_problem() {
        // R-8: an envelope naming no readable log restores the highlights
        // and says so, rather than silently doing nothing.
        use rust_log_view::infra::project_file::ProjectDocument;
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("orphan.rlvp");
        ProjectDocument {
            highlight_patterns: vec![HighlightPatternDto {
                pattern: "ERROR".into(),
                ..HighlightPatternDto::default()
            }],
            ..ProjectDocument::default()
        }
        .save(&path)
        .unwrap();

        let mut state = AppState::new();
        let doc = state.open_project(path, rust_log_view::types::FileEncoding::Utf8);
        assert!(doc.is_some(), "the document loaded even without a source");
        assert_eq!(state.highlight_patterns.len(), 1);
        let notice = state.ui_notice.expect("the user must be told");
        assert_eq!(notice.level, UiNoticeLevel::Error);
        assert!(notice.message.contains("no readable source log"));
    }
}
