use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Instant;

use eframe::egui;
use egui::{Color32, Rect, Sense, Shape, Stroke};

use rust_log_view::domain::row_handle::RowHandle;
use rust_log_view::domain::row_projection::RowProjectionPort;
use rust_log_view::infra::decoder::RawDecoder;
use rust_log_view::infra::row_projection_port::UnifiedRowProjector;
use rust_log_view::render::{
    byte_renderer::{VisualPositionMap, render_line},
    render_span::RenderSpan,
};

use crate::app::{ActiveView, AppState, LineDisplayMode, OpenFile, RenderCachePolicy};
use crate::ui::presentation::{
    DefaultLogProjection, HiddenBytesRule, HighlightRule, HighlightRuleSet, LogLinePresenter,
    PatternHighlightRule, PrecomputedSearchMatchRule, VisualToken,
};
use crate::ui::theme::{self, Palette};
use rust_log_view::application::{CommandRequest, JumpCommand};
use rust_log_view::domain::filter_pipeline::CompiledFilter;

mod gutter;

use gutter::*;

mod lines;
mod rail;
mod results;

/// Width of the bookmark column at the left edge of the gutter.
const GUTTER_MARK_WIDTH: f32 = 16.0;
/// Width of the column holding the search-hit tick.
const GUTTER_TICK_WIDTH: f32 = 6.0;
/// Space between the line number and the log text.
const GUTTER_PAD: f32 = 10.0;
/// Fewest digits the line-number column makes room for, so short files don't
/// look cramped.
const GUTTER_MIN_DIGITS: usize = 5;
/// Lines per band of the paper-style background. Bands are tied to the line
/// number, not the screen, so they travel with the text when scrolling.
const BAND_LINES: u64 = 3;
/// Width of the overview rail at the right edge of the log.
const RAIL_WIDTH: f32 = 14.0;

const SCROLL_LATENCY_TARGET_MS: f32 = 16.0;
const SEARCH_LATENCY_TARGET_MS: f32 = 50.0;

/// Wrapped-mode virtualization (P0-3): rows past the viewport are replaced
/// by spacers sized with a running row-height estimate, so per-frame work is
/// proportional to VISIBLE rows, not file size. Rows rendered just outside
/// the viewport keep fast scrolling from flashing blank.
const WRAPPED_OVERSCAN_ROWS: u64 = 2;
/// Smoothing factor for the wrapped row-height estimate (EMA). Heavier
/// weight on history keeps the scrollbar from twitching every frame while
/// still adapting when scrolling into a region of much taller rows.
const WRAPPED_EST_SMOOTHING: f32 = 0.8;

pub struct LogView {
    /// Keyed by the tab's stable `OpenFile::tab_id` — NOT by tab index.
    /// Index keys shift when a tab closes and would resurface cached lines
    /// from a different file (P0-4).
    tab_caches: HashMap<u64, TabRenderCacheStore>,
    /// The row range the last log render covered, end exclusive. The end
    /// drives the follow-tail pause (R-1), both ends draw the viewport on the
    /// overview rail; `None` when nothing was rendered.
    last_visible: Option<std::ops::Range<usize>>,
    /// Line the overview rail asked to bring to the middle of the viewport.
    rail_target: Option<u64>,
    /// The standing highlight patterns, compiled once per EDIT rather than
    /// once per frame (R-8). Keyed by `AppState::highlight_signature`, the
    /// same generation counter the token caches key on.
    highlight_cache: Option<(u64, CompiledHighlights)>,
}

#[derive(Clone)]
#[expect(clippy::struct_excessive_bools, reason = "legacy")]
struct LogLineVm {
    line_no: u64,
    content: Arc<str>,
    spans: Arc<Vec<RenderSpan>>,
    plain: Arc<str>,
    /// Maps byte offsets in the decoded source line to byte offsets in
    /// `content` (the visualized string). Search-match spans are produced
    /// against the decoded line and MUST be translated through this map
    /// before highlighting.
    visual_map: Arc<VisualPositionMap>,
    /// Per-line presentation tokens emitted by `LogLinePresenter`.
    /// Owns the semantic markup; the renderer translates these into
    /// background colours via `tokens_to_highlight_specs`.
    tokens: Vec<VisualToken>,
    /// True if this line has any search match. Drives the gutter
    /// indicator so users can spot hit lines without scrolling.
    has_hits: bool,
    is_current_match: bool,
    is_selected: bool,
    is_bookmarked: bool,
}

impl LogLineVm {
    fn gutter_row(&self) -> GutterRow {
        GutterRow {
            line_no: self.line_no,
            hit: if self.is_current_match {
                HitState::Current
            } else if self.has_hits {
                HitState::Hit
            } else {
                HitState::None
            },
            selected: self.is_selected,
            bookmarked: self.is_bookmarked,
        }
    }
}

/// Highlight patterns compiled once per frame and shared by every rendered
/// line (R-8).
type CompiledHighlights = Arc<Vec<(u8, CompiledFilter)>>;

/// One flattened row of the search-results view: (line number, is a match
/// line, decoded content).
type ResultRow = (u64, bool, String);

// Cache keys are equality-compared composite structs, NOT hand-folded u64
// hashes: XOR-of-products can collide (serving stale renders — the N-15/16
// bug class), and a forgotten component is invisible. With a struct, adding
// an invalidation input is a type change the compiler propagates.

/// Everything the cached line VMs (decoded + visualized text) depend on.
#[derive(Clone, PartialEq, Eq)]
struct LineRevKey {
    decode_nonce: u64,
    config_sig: u64,
}

/// Everything the cached highlight tokens depend on. Includes the decode
/// nonce (an encoding re-open replaces the tab in place and resets
/// `search_generation`, which alone would collide) and the render-config
/// signature (token spans are VISUAL coordinates built from the config's
/// position map). The navigation cursor is deliberately absent: tokens
/// don't read it, and keying on it would flush the cache on every F3.
#[derive(Clone, PartialEq, Eq)]
struct HighlightRevKey {
    decode_nonce: u64,
    config_sig: u64,
    generation: u64,
    match_count: usize,
    /// Bumped by every edit to the standing highlight patterns (R-8):
    /// they are an input to the cached tokens just like the search results.
    highlight_generation: u64,
}

/// Everything the flattened results-row list depends on.
#[derive(Clone, PartialEq, Eq)]
struct ResultsRowsKey {
    decode_nonce: u64,
    generation: u64,
    match_count: usize,
    /// (total context lines, before, after) when a context expansion exists.
    context: Option<(u64, u64, u64)>,
}

#[derive(Default)]
struct TabRenderCacheStore {
    line_vm: HashMap<u64, LogLineVm>,
    line_vm_order: VecDeque<u64>,
    tokens: HashMap<u64, Vec<VisualToken>>,
    token_order: VecDeque<u64>,
    highlight_revision: Option<HighlightRevKey>,
    line_revision: Option<LineRevKey>,
    /// Flattened rows of the results view, keyed by a content revision.
    /// Rebuilding (and String-cloning) the full result list every frame
    /// collapsed scrolling beyond ~100k results (S-3 / item 13).
    results_rows: Option<(ResultsRowsKey, Arc<Vec<ResultRow>>)>,
    /// Running estimate of one wrapped row's height in points (P0-3
    /// virtualization). `None` until the first wrapped frame measures real
    /// rows; kept across frames so the scrollbar length is stable.
    wrapped_row_height_est: Option<f32>,
    /// Search hits per rail pixel. Only rebuilt when the hits or the rail's
    /// height change: a million-hit result must not be walked every frame.
    rail_bins: Option<(RailKey, Arc<Vec<u32>>)>,
}

/// Everything the overview rail's hit bins depend on.
#[derive(Clone, PartialEq, Eq)]
struct RailKey {
    generation: u64,
    match_count: usize,
    total_lines: u64,
    bins: usize,
}

impl TabRenderCacheStore {
    fn set_line_revision(&mut self, revision: LineRevKey) {
        if self.line_revision.as_ref() != Some(&revision) {
            self.line_vm.clear();
            self.line_vm_order.clear();
            self.line_revision = Some(revision);
        }
    }

    fn set_highlight_revision(&mut self, revision: HighlightRevKey) {
        if self.highlight_revision.as_ref() != Some(&revision) {
            self.tokens.clear();
            self.token_order.clear();
            self.highlight_revision = Some(revision);
        }
    }

    fn line_vm(
        &mut self,
        line_no: u64,
        policy: RenderCachePolicy,
        factory: impl FnOnce() -> LogLineVm,
    ) -> LogLineVm {
        if let Some(vm) = self.line_vm.get(&line_no) {
            return vm.clone();
        }
        let vm = factory();
        self.line_vm.insert(line_no, vm.clone());
        self.line_vm_order.push_back(line_no);
        while self.line_vm_order.len() > policy.max_line_vm_entries {
            if let Some(old) = self.line_vm_order.pop_front() {
                self.line_vm.remove(&old);
            }
        }
        vm
    }

    fn results_rows(
        &mut self,
        revision: ResultsRowsKey,
        factory: impl FnOnce() -> Vec<ResultRow>,
    ) -> Arc<Vec<ResultRow>> {
        if let Some((rev, rows)) = &self.results_rows
            && *rev == revision
        {
            return Arc::clone(rows);
        }
        let rows = Arc::new(factory());
        self.results_rows = Some((revision, Arc::clone(&rows)));
        rows
    }

    fn tokens(
        &mut self,
        line_no: u64,
        policy: RenderCachePolicy,
        factory: impl FnOnce() -> Vec<VisualToken>,
    ) -> Vec<VisualToken> {
        if let Some(tokens) = self.tokens.get(&line_no) {
            return tokens.clone();
        }
        let tokens = factory();
        self.tokens.insert(line_no, tokens.clone());
        self.token_order.push_back(line_no);
        while self.token_order.len() > policy.max_highlight_entries {
            if let Some(old) = self.token_order.pop_front() {
                self.tokens.remove(&old);
            }
        }
        tokens
    }
}

/// Key for the line-VM cache: decoded text + visualization both feed the
/// cached VMs, so a View-menu toggle must invalidate them just like an
/// encoding change does (N-16).
fn line_rev_key(
    file: &OpenFile,
    config: &rust_log_view::render::render_span::RenderConfig,
) -> LineRevKey {
    LineRevKey {
        decode_nonce: file.decode_refresh_nonce,
        config_sig: config.signature(),
    }
}

/// Key for the highlight/token cache. `search_generation` makes a NEW query
/// with the same match count invalidate stale highlights (N-15); the match
/// count keeps streaming results appearing while a search is running.
fn highlight_rev_key(
    file: &OpenFile,
    config: &rust_log_view::render::render_span::RenderConfig,
    highlight_generation: u64,
) -> HighlightRevKey {
    HighlightRevKey {
        decode_nonce: file.decode_refresh_nonce,
        config_sig: config.signature(),
        generation: file.search_generation,
        match_count: file.search_matches.len(),
        highlight_generation,
    }
}

/// Key for the flattened results-row cache (item 13). Excludes the
/// navigation cursor: stepping through matches must not re-clone the list.
fn results_rows_key(file: &OpenFile) -> ResultsRowsKey {
    ResultsRowsKey {
        decode_nonce: file.decode_refresh_nonce,
        generation: file.search_generation,
        match_count: file.search_matches.len(),
        context: file.search_context.as_ref().map(|ex| {
            let lines: u64 = ex.blocks.iter().map(|b| b.lines.len() as u64).sum();
            (lines, ex.context.before, ex.context.after)
        }),
    }
}

struct VisibleRangeCalculator;

impl VisibleRangeCalculator {
    fn from_row_range(row_range: std::ops::Range<usize>) -> std::ops::Range<u64> {
        (row_range.start as u64 + 1)..(row_range.end as u64 + 1)
    }
}

struct LogViewport {
    visible_range: std::ops::Range<u64>,
}

impl LogViewport {
    fn new(visible_range: std::ops::Range<u64>) -> Self {
        Self { visible_range }
    }

    fn build_line_vms(
        &self,
        file: &OpenFile,
        config: &rust_log_view::render::render_span::RenderConfig,
        cache_store: &mut TabRenderCacheStore,
        highlights: &CompiledHighlights,
    ) -> Vec<LogLineVm> {
        self.visible_range
            .clone()
            .map(|line_no| build_row_vm(file, config, cache_store, line_no, highlights))
            .collect()
    }
}

/// Build (or fetch from cache) one line's render VM with its highlight
/// tokens and per-frame flags. THE single row-construction path — the
/// NoWrap and Wrapped renderers both go through here, so a presentation
/// fix (highlight rules, visual-map span translation (P0-1), cache
/// invalidation (N-15/N-16)) can never apply to one display mode and miss
/// the other.
fn build_row_vm(
    file: &OpenFile,
    config: &rust_log_view::render::render_span::RenderConfig,
    cache_store: &mut TabRenderCacheStore,
    line_no: u64,
    highlights: &CompiledHighlights,
) -> LogLineVm {
    let mut vm = cache_store.line_vm(line_no, file.render_cache.policy, || {
        let handle = RowHandle::new(0, line_no, 0, file.decode_refresh_nonce as u32);
        let decoder = RawDecoder::new(file.domain.log_file.encoding);
        let projector = UnifiedRowProjector::new(&file.domain.log_file, &decoder, config.clone());
        let (source, projected) = projector
            .project(handle)
            .map(|p| (p.raw, p.visual))
            .unwrap_or_else(|_| {
                let msg = format!("[read error on line {line_no}]");
                (msg.clone(), msg)
            });
        let visual_map = Arc::new(VisualPositionMap::build(&source, config));
        let content = Arc::<str>::from(projected);
        let spans = render_line(&content, config);
        let plain = Arc::<str>::from(spans_to_plain_text(&spans));
        LogLineVm {
            line_no,
            content,
            spans: Arc::new(spans),
            plain,
            visual_map,
            tokens: Vec::new(),
            has_hits: false,
            is_current_match: false,
            is_selected: false,
            is_bookmarked: false,
        }
    });
    let tokens = cache_store.tokens(line_no, file.render_cache.policy, || {
        // `search_matches` is in ascending line order, so binary search
        // replaces a linear scan that ran result-count × visible-lines
        // times per frame (S-4).
        let line_matches: Vec<(usize, usize)> = file
            .search_matches
            .binary_search_by_key(&line_no, |m| m.line_number())
            .ok()
            .map(|i| {
                // Translate decoded-string spans into visual coordinates so
                // highlights survive TAB / control-char replacement (P0-1).
                file.search_matches[i]
                    .match_spans
                    .iter()
                    .filter_map(|&sp| vm.visual_map.map_span(sp))
                    .collect()
            })
            .unwrap_or_default();
        let presenter = build_line_presenter(line_matches, Arc::clone(highlights));
        // Drop the synthetic base `Text` token: the callers already lay
        // out the full string via `RenderSpan`s, so a base coverage token
        // is redundant noise that would inflate the spec list passed to
        // the painter.
        presenter
            .present_tokens(&vm.content)
            .into_iter()
            .filter(|t| !matches!(t.token_kind, super::presentation::TokenKind::Text))
            .collect()
    });
    vm.has_hits = tokens
        .iter()
        .any(|t| matches!(t.token_kind, super::presentation::TokenKind::SearchMatch));
    vm.tokens = tokens;
    vm.is_current_match = file.navigation.current_match_line() == Some(line_no);
    vm.is_selected = file.ui.selected_line == Some(line_no);
    vm.is_bookmarked = file.bookmarks.contains(&line_no);
    vm
}

/// Jump-to-line scroll handling shared by the NoWrap and Wrapped render
/// paths. `row_height` is the exact row height for NoWrap and the running
/// estimate for Wrapped — since the wrapped virtualization sizes its
/// spacers with the same estimate, the offset lands the target inside the
/// rendered window either way and the row-level `scroll_to_me` fine-centers
/// it.
struct JumpScroll {
    row_height: f32,
    /// From the overview rail: put this line mid-viewport.
    rail_target: Option<u64>,
    viewport_height: f32,
}

impl JumpScroll {
    fn build_scroll_area(
        &self,
        base: egui::ScrollArea,
        scroll_to: Option<u64>,
    ) -> egui::ScrollArea {
        if let Some(line_no) = self.rail_target {
            let top = line_no.saturating_sub(1) as f32 * self.row_height;
            return base.vertical_scroll_offset((top - self.viewport_height / 2.0).max(0.0));
        }
        match scroll_to {
            Some(line_no) if line_no > 0 => {
                base.vertical_scroll_offset(line_no.saturating_sub(1) as f32 * self.row_height)
            }
            _ => base,
        }
    }

    fn resolve_after_render(
        &self,
        state: &mut AppState,
        requested_line: Option<u64>,
        rendered_target_line: Option<u64>,
    ) {
        let should_clear = match (requested_line, state.active()) {
            (Some(req), Some(file)) if req > file.domain.log_file.total_lines() => true,
            (Some(_), _) if rendered_target_line.is_some() => true,
            _ => false,
        };
        if should_clear && let Some(file) = state.active_mut() {
            file.ui.clear_scroll();
        }
    }
}

impl LogView {
    pub fn new() -> Self {
        Self {
            tab_caches: HashMap::new(),
            last_visible: None,
            rail_target: None,
            highlight_cache: None,
        }
    }

    /// Compiled highlight patterns for this frame. Recompiles only when the
    /// pattern set actually changed — a regex build per frame per pattern is
    /// pure waste when nothing was edited.
    fn compiled_highlights(&mut self, state: &AppState) -> CompiledHighlights {
        let generation = state.highlight_signature();
        match &self.highlight_cache {
            Some((cached_gen, cached)) if *cached_gen == generation => Arc::clone(cached),
            _ => {
                let compiled: CompiledHighlights = Arc::new(state.compiled_highlights());
                self.highlight_cache = Some((generation, Arc::clone(&compiled)));
                compiled
            }
        }
    }

    fn cache_store_mut(&mut self, state: &AppState) -> Option<&mut TabRenderCacheStore> {
        let tab_id = state.active()?.tab_id;
        Some(self.tab_caches.entry(tab_id).or_default())
    }

    pub fn show(&mut self, ui: &mut egui::Ui, state: &mut AppState) {
        // Drop caches for tabs that no longer exist so a closed tab can
        // never leak its rendered lines into another file, nor leak memory.
        self.tab_caches
            .retain(|id, _| state.open_files.iter().any(|f| f.tab_id == *id));
        let view = state.active().map(|f| f.ui.view);
        match view {
            Some(ActiveView::LogView) => self.show_log(ui, state),
            Some(ActiveView::SearchResults) => self.show_search_results(ui, state),
            _ => {}
        }
    }

    fn show_log(&mut self, ui: &mut egui::Ui, state: &mut AppState) {
        self.last_visible = None;
        let full = ui.available_rect_before_wrap();
        let rail_rect = Rect::from_min_max(
            egui::pos2(full.right() - RAIL_WIDTH, full.top()),
            full.right_bottom(),
        );
        let mut body = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("log_body")
                .max_rect(full.with_max_x(rail_rect.left())),
        );
        // Rows sit edge to edge: the bands would show gaps otherwise, and
        // jump offsets assume a pitch of exactly one row height.
        body.spacing_mut().item_spacing.y = 0.0;
        match state.line_display_mode {
            LineDisplayMode::NoWrap => self.render_nowrap(&mut body, state),
            LineDisplayMode::Wrapped => self.render_wrapped(&mut body, state),
        }
        self.update_follow_pause(state);
        self.show_rail(ui, rail_rect, state);
        ui.advance_cursor_after_rect(full);
    }
}

/// Width in points of `columns` monospace characters, or `None` when the
/// user asked for "wrap at the panel edge" (R-8).
fn wrap_width_points(ui: &egui::Ui, columns: u32) -> Option<f32> {
    if columns == 0 {
        return None;
    }
    let font_id = egui::TextStyle::Monospace.resolve(ui.style());
    // Monospace: every glyph is the same advance, so one probe is enough.
    let char_width = ui.fonts(|f| f.glyph_width(&font_id, 'M')).max(1.0);
    Some(char_width * columns as f32)
}

/// Build the per-line presenter used by both the LogView and the
/// search-results renderer.
///
/// Composes three `HighlightRule` impls:
/// - `PatternHighlightRule` → emits `PatternMatch` tokens for the user's
///   standing colour-coded patterns (R-8).
/// - `PrecomputedSearchMatchRule` → emits `SearchMatch` tokens for the
///   byte ranges already produced by the search engine.
/// - `HiddenBytesRule` → always on; emits `HiddenChar` tokens for any
///   `\xNN` escape the byte renderer left in the projected text.
///
/// Returning a single presenter from one place keeps the rule pipeline
/// (Open/Closed extension point) and the projection strategy in lockstep
/// across all view sites — adding a new rule means adding one line here.
fn build_line_presenter(
    line_matches: Vec<(usize, usize)>,
    highlights: CompiledHighlights,
) -> LogLinePresenter {
    let rules: Vec<Box<dyn HighlightRule>> = vec![
        Box::new(PatternHighlightRule::new(highlights)),
        Box::new(PrecomputedSearchMatchRule::new(line_matches)),
        Box::new(HiddenBytesRule),
    ];
    LogLinePresenter::new(
        Arc::new(DefaultLogProjection),
        Arc::new(HighlightRuleSet::new(rules)),
    )
}

#[expect(clippy::too_many_arguments, reason = "legacy")]
fn render_selectable_line(
    ui: &mut egui::Ui,
    spans: &[RenderSpan],
    content: &str,
    tokens: &[VisualToken],
    is_current_match: bool,
    config: &rust_log_view::render::render_span::RenderConfig,
    view_settings: crate::app::ViewSettings,
    is_focused_line: bool,
    wrap: bool,
) -> egui::Response {
    let badge_ctx = super::BadgeRenderContext {
        view: view_settings,
        is_focused_line,
    };
    let job = if tokens.is_empty() {
        super::spans_to_layout_job_with_badge_context(spans, badge_ctx, ui.ctx())
    } else {
        let specs = super::tokens_to_highlight_specs(tokens, is_current_match);
        super::spans_to_layout_job_layered(content, &specs, config, badge_ctx, ui.ctx())
    };
    ui.add(egui::Label::new(job).wrap_mode(if wrap {
        egui::TextWrapMode::Wrap
    } else {
        egui::TextWrapMode::Extend
    }))
}

/// Right-click context menu offering "Open Detail" and "Copy" for the line.
#[expect(clippy::too_many_arguments, reason = "legacy")]
pub(crate) fn attach_context_menu(
    response: &egui::Response,
    line_no: u64,
    full_content: &str,
    plain_display: &str,
    detail_to: &mut Option<(u64, String)>,
    copy_text: &mut Option<String>,
    bookmark_to: &mut Option<u64>,
) {
    response.context_menu(|ui| {
        if ui.button("Show full line").clicked() {
            *detail_to = Some((line_no, full_content.to_string()));
            ui.close_menu();
        }
        if ui.button("Bookmark").clicked() {
            *bookmark_to = Some(line_no);
            ui.close_menu();
        }
        if ui.button("Copy line").clicked() {
            let payload = if !full_content.is_empty() {
                full_content.to_string()
            } else {
                plain_display.to_string()
            };
            *copy_text = Some(payload);
            ui.close_menu();
        }
    });
}

fn format_query_value(val: &rust_log_view::types::QueryValue, p: &Palette) -> (String, Color32) {
    let cell = val.to_cell();
    let color = color_for_kind(cell.kind, p);
    (cell.text, color)
}

fn color_for_kind(kind: rust_log_view::domain::query::ValueKind, p: &Palette) -> Color32 {
    use rust_log_view::domain::query::ValueKind;
    match kind {
        ValueKind::Integer | ValueKind::Decimal => p.accent,
        ValueKind::Boolean => p.ok,
        ValueKind::DateTime | ValueKind::Null => p.ink_dim,
        ValueKind::String => p.ink,
    }
}

/// A line of secondary text in an otherwise empty view.
fn show_note(ui: &mut egui::Ui, text: &str) {
    let color = Palette::for_ui(ui).ink_dim;
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        ui.add_space(14.0);
        ui.colored_label(color, text);
    });
}

fn spans_to_plain_text(spans: &[RenderSpan]) -> String {
    let mut s = String::new();
    for span in spans {
        match span {
            RenderSpan::Normal(t)
            | RenderSpan::Replacement(t, _)
            | RenderSpan::NewlineSymbol(t) => s.push_str(t),
            RenderSpan::Truncated { shown, total } => {
                s.push_str(&format!(" [… +{} chars]", total - shown));
            }
        }
    }
    s
}

impl Default for LogView {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
