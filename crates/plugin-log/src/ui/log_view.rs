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

/// What the user did in one row's gutter this frame.
#[derive(Clone, Copy, Default)]
struct GutterOutcome {
    line_clicked: bool,
    bookmark_toggled: bool,
}

/// How a line relates to the current search.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HitState {
    None,
    Hit,
    Current,
}

#[derive(Clone, Copy)]
struct GutterRow {
    line_no: u64,
    hit: HitState,
    selected: bool,
    bookmarked: bool,
}

/// Digits the line-number column has to fit for a file of `total` rows.
fn gutter_digits(total: u64) -> usize {
    total.to_string().len().max(GUTTER_MIN_DIGITS)
}

/// One painted widget per row rather than a row of buttons: a screen of log is
/// a hundred rows, and the column has to stay pixel-stable whatever the marks.
struct GutterView;
impl GutterView {
    fn show(ui: &mut egui::Ui, row: GutterRow, digits: usize, row_height: f32) -> GutterOutcome {
        let p = Palette::for_ui(ui);
        let font = egui::TextStyle::Monospace.resolve(ui.style());
        let char_width = ui.fonts(|f| f.glyph_width(&font, '0'));
        let number_width = digits as f32 * char_width;
        let width = GUTTER_MARK_WIDTH + GUTTER_TICK_WIDTH + number_width + GUTTER_PAD;
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, row_height), Sense::click());
        let mark_rect = Rect::from_min_size(rect.min, egui::vec2(GUTTER_MARK_WIDTH, row_height));
        let over_mark = resp.hover_pos().is_some_and(|pos| mark_rect.contains(pos));
        let painter = ui.painter();

        if row.bookmarked || over_mark {
            painter.text(
                mark_rect.center(),
                egui::Align2::CENTER_CENTER,
                if row.bookmarked { "◆" } else { "◇" },
                font.clone(),
                if row.bookmarked { p.mark } else { p.ink_dim },
            );
        }
        if row.hit != HitState::None {
            let x = rect.left() + GUTTER_MARK_WIDTH;
            let tick = Rect::from_min_max(
                egui::pos2(x, rect.top()),
                egui::pos2(x + 3.0, rect.bottom()),
            );
            let color = if row.hit == HitState::Current {
                p.hit
            } else {
                p.hit_fill()
            };
            painter.rect_filled(tick, 0.0, color);
        }
        painter.text(
            egui::pos2(
                rect.left() + GUTTER_MARK_WIDTH + GUTTER_TICK_WIDTH + number_width,
                rect.center().y,
            ),
            egui::Align2::RIGHT_CENTER,
            row.line_no.to_string(),
            font,
            if row.selected {
                p.accent
            } else if row.hit == HitState::None {
                p.ink_dim
            } else {
                p.ink
            },
        );

        let clicked_mark = resp.clicked()
            && resp
                .interact_pointer_pos()
                .is_some_and(|pos| mark_rect.contains(pos));
        let outcome = GutterOutcome {
            line_clicked: resp.clicked() && !clicked_mark,
            bookmark_toggled: clicked_mark,
        };
        if over_mark {
            resp.on_hover_text("Bookmark (Ctrl+B)");
        }
        outcome
    }
}

/// One row of the log: its background band, its selection, and `add` for the
/// contents. The height is exact outside wrapped mode, because `show_rows`
/// works out which rows are on screen from the height it was told; a row
/// shorter than that leaves the bottom of the viewport unpainted.
#[expect(clippy::too_many_arguments, reason = "legacy")]
fn show_row(
    ui: &mut egui::Ui,
    row_height: f32,
    wrap: bool,
    band: bool,
    selected: bool,
    add: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    let p = Palette::for_ui(ui);
    let background = ui.painter().add(Shape::Noop);
    let align = if wrap {
        egui::Align::TOP
    } else {
        egui::Align::Center
    };
    let response = ui
        .allocate_ui_with_layout(
            egui::vec2(ui.available_width(), row_height),
            egui::Layout::left_to_right(align),
            |ui| {
                ui.set_min_height(row_height);
                add(ui);
            },
        )
        .response;
    // The clip rect, not the row: a short line's background still has to
    // reach across the window.
    let full = Rect::from_x_y_ranges(ui.clip_rect().x_range(), response.rect.y_range());
    let mut shapes = Vec::new();
    if band {
        shapes.push(Shape::rect_filled(full, 0.0, p.band));
    }
    if selected {
        shapes.push(Shape::rect_filled(full, 0.0, p.selection_fill()));
        let bar = Rect::from_min_max(full.min, egui::pos2(full.left() + 2.0, full.bottom()));
        shapes.push(Shape::rect_filled(bar, 0.0, p.accent));
    }
    ui.painter().set(background, Shape::Vec(shapes));
    response
}

fn band_of(line_no: u64) -> bool {
    (line_no.saturating_sub(1) / BAND_LINES) % 2 == 1
}

/// Line under height `y` of a rail `height` tall, for a file of `total` lines.
fn rail_line_at(y: f32, height: f32, total: u64) -> u64 {
    if height <= 0.0 || total == 0 {
        return 1;
    }
    let fraction = (y / height).clamp(0.0, 1.0) as f64;
    ((fraction * total as f64) as u64 + 1).min(total)
}

/// Height on the rail of the start of `line_no`, as a fraction of the rail.
fn rail_fraction(line_no: u64, total: u64) -> f32 {
    if total == 0 {
        return 0.0;
    }
    (line_no.saturating_sub(1) as f64 / total as f64) as f32
}

/// Count the hits falling in each of `bins` equal slices of the file.
fn rail_bins(lines: impl Iterator<Item = u64>, total: u64, bins: usize) -> Vec<u32> {
    let mut out = vec![0u32; bins];
    if bins == 0 || total == 0 {
        return out;
    }
    for line in lines {
        let idx = (rail_fraction(line, total) * bins as f32) as usize;
        out[idx.min(bins - 1)] += 1;
    }
    out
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

    /// The whole file at a glance: where the hits cluster, where the
    /// bookmarks are, and which part is on screen. Click or drag to go there.
    #[expect(clippy::too_many_lines, reason = "legacy")]
    fn show_rail(&mut self, ui: &mut egui::Ui, rect: Rect, state: &mut AppState) {
        let p = Palette::for_ui(ui);
        let bins_wanted = rect.height().max(0.0) as usize;
        let last_visible = self.last_visible.clone();
        let Some(cache_store) = self.cache_store_mut(state) else {
            return;
        };
        let Some(file) = state.active() else {
            return;
        };
        let total = file.domain.log_file.total_lines();
        if total == 0 {
            return;
        }

        let key = RailKey {
            generation: file.search_generation,
            match_count: file.search_matches.len(),
            total_lines: total,
            bins: bins_wanted,
        };
        let bins = match &cache_store.rail_bins {
            Some((cached, bins)) if *cached == key => Arc::clone(bins),
            _ => {
                let bins = Arc::new(rail_bins(
                    file.search_matches.iter().map(|m| m.line_number()),
                    total,
                    bins_wanted,
                ));
                cache_store.rail_bins = Some((key, Arc::clone(&bins)));
                bins
            }
        };

        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, p.panel);
        painter.vline(rect.left(), rect.y_range(), Stroke::new(1.0_f32, p.rule));
        let inner = rect.shrink2(egui::vec2(2.0, 0.0));

        // Log scale: one hit has to stay visible beside a burst of thousands.
        let most = bins.iter().copied().max().unwrap_or(0);
        if most > 0 {
            let denominator = ((most + 1) as f32).ln();
            for (i, &count) in bins.iter().enumerate() {
                if count == 0 {
                    continue;
                }
                let strength = ((count + 1) as f32).ln() / denominator;
                let y = rect.top() + i as f32;
                painter.rect_filled(
                    Rect::from_x_y_ranges(inner.x_range(), y..=y + 1.0),
                    0.0,
                    theme::with_alpha(p.hit, (60.0 + 195.0 * strength) as u8),
                );
            }
        }
        let y_of = |line: u64| rect.top() + rail_fraction(line, total) * rect.height();
        for &line in &file.bookmarks {
            let y = y_of(line);
            painter.rect_filled(
                Rect::from_x_y_ranges(inner.x_range(), y..=y + 2.0),
                0.0,
                p.mark,
            );
        }
        if let Some(range) = &last_visible {
            let top = y_of(range.start as u64 + 1);
            let bottom = y_of(range.end as u64 + 1).max(top + 8.0).min(rect.bottom());
            let window =
                Rect::from_x_y_ranges(rect.x_range(), top..=bottom).shrink2(egui::vec2(1.0, 0.0));
            painter.rect_filled(window, 1.0, theme::with_alpha(p.ink, 36));
            painter.rect_stroke(
                window,
                1.0,
                Stroke::new(1.0_f32, theme::with_alpha(p.ink, 150)),
                egui::StrokeKind::Inside,
            );
        }

        let resp = ui.interact(rect, ui.id().with("overview_rail"), Sense::click_and_drag());
        if let Some(pos) = resp.interact_pointer_pos()
            && (resp.clicked() || resp.dragged())
        {
            self.rail_target = Some(rail_line_at(pos.y - rect.top(), rect.height(), total));
            ui.ctx().request_repaint();
        }
        if let Some(pos) = resp.hover_pos() {
            let line = rail_line_at(pos.y - rect.top(), rect.height(), total);
            resp.on_hover_text_at_pointer(format!("Line {}", theme::format_count(line)));
        }
    }

    /// R-1: `tail -f` must yield to the reader. Once the viewport no longer
    /// reaches the last line the user has scrolled back, so following pauses
    /// (and resumes the moment they return to the bottom) instead of yanking
    /// the view away mid-read.
    fn update_follow_pause(&self, state: &mut AppState) {
        let Some(end) = self.last_visible.as_ref().map(|r| r.end) else {
            return;
        };
        let Some(file) = state.active_mut() else {
            return;
        };
        if !file.follow_tail {
            file.follow_paused = false;
            return;
        }
        let total = file.domain.log_file.total_lines() as usize;
        // `end` is exclusive; allow a row of slack so rounding in the
        // virtualizer does not flap the state every frame.
        file.follow_paused = total > 0 && end + 1 < total;
    }

    /// Single-ScrollArea NoWrap render. Line numbers scroll together with
    /// content (no split-pane). The selected row gets an amber border so
    /// it stands out.
    #[expect(clippy::too_many_lines, reason = "legacy")]
    fn render_nowrap(&mut self, ui: &mut egui::Ui, state: &mut AppState) {
        let Some(total) = state
            .active()
            .map(|f| f.domain.log_file.total_lines() as usize)
        else {
            return;
        };
        if total == 0 {
            show_note(ui, "This file is empty.");
            return;
        }
        let row_height = super::monospace_row_height(ui);
        let config = state.render_config.clone();
        let scroll_to = state.active().and_then(|f| f.ui.scroll_to_line);
        let highlights: CompiledHighlights = self.compiled_highlights(state);
        let highlight_generation = state.highlight_signature();

        let mut clicked_line_no: Option<u64> = None;
        let mut bookmark_line_no: Option<u64> = None;
        let mut detail_to: Option<(u64, String)> = None;
        let mut copy_text: Option<String> = None;
        let mut visible: Option<std::ops::Range<usize>> = None;
        let digits = gutter_digits(total as u64);
        let rail_target = self.rail_target.take();
        let viewport_height = ui.available_height();

        let started = Instant::now();
        let mut rendered_target_line: Option<u64> = None;
        let Some(cache_store) = self.cache_store_mut(state) else {
            return;
        };
        if let Some(file) = state.active() {
            cache_store.set_line_revision(line_rev_key(file, &config));
            cache_store.set_highlight_revision(highlight_rev_key(
                file,
                &config,
                highlight_generation,
            ));
        }
        let scroll_strategy = JumpScroll {
            row_height,
            rail_target,
            viewport_height,
        };
        scroll_strategy
            .build_scroll_area(
                egui::ScrollArea::both()
                    .id_salt("log_view_scroll_nowrap")
                    .auto_shrink(false),
                scroll_to,
            )
            .show_rows(ui, row_height, total, |ui, row_range| {
                visible = Some(row_range.clone());
                let visible_range = VisibleRangeCalculator::from_row_range(row_range);
                let viewport = LogViewport::new(visible_range);
                let Some(file) = state.active() else {
                    return;
                };
                for vm in viewport.build_line_vms(file, &config, cache_store, &highlights) {
                    let row = show_row(
                        ui,
                        row_height,
                        false,
                        band_of(vm.line_no),
                        vm.is_selected,
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            let gutter = GutterView::show(ui, vm.gutter_row(), digits, row_height);
                            if gutter.line_clicked {
                                clicked_line_no = Some(vm.line_no);
                            }
                            if gutter.bookmark_toggled {
                                bookmark_line_no = Some(vm.line_no);
                            }
                            let resp = render_selectable_line(
                                ui,
                                vm.spans.as_ref(),
                                &vm.content,
                                &vm.tokens,
                                vm.is_current_match,
                                &config,
                                state.view_settings,
                                vm.is_selected,
                                false,
                            );
                            if resp.clicked() {
                                clicked_line_no = Some(vm.line_no);
                            }
                            attach_context_menu(
                                &resp,
                                vm.line_no,
                                &vm.content,
                                &vm.plain,
                                &mut detail_to,
                                &mut copy_text,
                                &mut bookmark_line_no,
                            );
                        },
                    );
                    if scroll_to == Some(vm.line_no) {
                        rendered_target_line = Some(vm.line_no);
                        row.scroll_to_me(Some(egui::Align::Center));
                    }
                }
            });

        self.last_visible = visible;
        scroll_strategy.resolve_after_render(state, scroll_to, rendered_target_line);
        let elapsed = started.elapsed().as_secs_f32() * 1000.0;
        if elapsed > SCROLL_LATENCY_TARGET_MS {
            state.debug_log.warn(format!(
                "[LatencyRegression][Scroll] {:.1}ms > {:.1}ms",
                elapsed, SCROLL_LATENCY_TARGET_MS
            ));
        }
        self.apply_row_actions(
            state,
            ui.ctx(),
            clicked_line_no,
            detail_to,
            copy_text,
            bookmark_line_no,
        );
    }

    #[expect(clippy::too_many_lines, reason = "legacy")]
    fn render_wrapped(&mut self, ui: &mut egui::Ui, state: &mut AppState) {
        let Some(total) = state
            .active()
            .map(|f| f.domain.log_file.total_lines() as usize)
        else {
            return;
        };
        if total == 0 {
            show_note(ui, "This file is empty.");
            return;
        }
        let config = state.render_config.clone();
        let scroll_to = state.active().and_then(|f| f.ui.scroll_to_line);
        let highlights: CompiledHighlights = self.compiled_highlights(state);
        let highlight_generation = state.highlight_signature();
        // R-8: a fixed wrap column count keeps long lines readable instead
        // of letting them run to the width of a maximized window. 0 means
        // "wrap at the panel edge" (the previous behaviour).
        let wrap_width = wrap_width_points(ui, state.appearance.wrap_columns);

        let mut clicked_line_no: Option<u64> = None;
        let mut bookmark_line_no: Option<u64> = None;
        let mut detail_to: Option<(u64, String)> = None;
        let mut copy_text: Option<String> = None;

        let started = Instant::now();
        let mut rendered_target_line: Option<u64> = None;
        let mut visible: Option<std::ops::Range<usize>> = None;
        let single_row_height = super::monospace_row_height(ui);
        let digits = gutter_digits(total as u64);
        let rail_target = self.rail_target.take();
        let viewport_height = ui.available_height();
        let Some(cache_store) = self.cache_store_mut(state) else {
            return;
        };
        if let Some(file) = state.active() {
            cache_store.set_line_revision(line_rev_key(file, &config));
            cache_store.set_highlight_revision(highlight_rev_key(
                file,
                &config,
                highlight_generation,
            ));
        }
        // P0-3 permanent fix: virtualize. Off-screen rows become spacers
        // sized with a measured row-height estimate, so each frame builds
        // only the visible rows (plus overscan) — Wrapped no longer walks
        // all N lines per frame and works on multi-million-line files. The
        // estimate makes far-scroll positions approximate; the estimate
        // adapts as rows are measured.
        let est = cache_store
            .wrapped_row_height_est
            .unwrap_or(single_row_height)
            .max(1.0);
        let scroll_strategy = JumpScroll {
            row_height: est,
            rail_target,
            viewport_height,
        };
        scroll_strategy
            .build_scroll_area(
                egui::ScrollArea::vertical()
                    .id_salt("log_view_scroll_wrapped")
                    .auto_shrink(false),
                scroll_to,
            )
            .show_viewport(ui, |ui, viewport| {
                let file = match state.active() {
                    Some(f) => f,
                    None => return,
                };
                let total = total as u64;
                // Viewport coordinates are content-local; capture the
                // content origin BEFORE the top spacer so cursor positions
                // can be compared against `viewport`.
                let content_origin = ui.cursor().top();
                let first_visible = ((viewport.min.y / est).floor().max(0.0) as u64 + 1).min(total);
                let first_line = first_visible.saturating_sub(WRAPPED_OVERSCAN_ROWS).max(1);
                ui.add_space((first_line - 1) as f32 * est);

                let bottom_limit = viewport.max.y + WRAPPED_OVERSCAN_ROWS as f32 * est;
                let rows_top = ui.cursor().top();
                let mut line_no = first_line;
                while line_no <= total {
                    if ui.cursor().top() - content_origin > bottom_limit {
                        break;
                    }
                    let vm = build_row_vm(file, &config, cache_store, line_no, &highlights);
                    let row = show_row(
                        ui,
                        single_row_height,
                        true,
                        band_of(vm.line_no),
                        vm.is_selected,
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            let gutter =
                                GutterView::show(ui, vm.gutter_row(), digits, single_row_height);
                            if gutter.line_clicked {
                                clicked_line_no = Some(vm.line_no);
                            }
                            if gutter.bookmark_toggled {
                                bookmark_line_no = Some(vm.line_no);
                            }
                            // R-8: cap the TEXT column, not the row: the gutter
                            // has already taken its share of the width. Wrapped
                            // rows hang under the text, not under the number.
                            let text_width = wrap_width
                                .unwrap_or(f32::INFINITY)
                                .min(ui.available_width().max(1.0));
                            let resp = ui
                                .allocate_ui(egui::vec2(text_width, single_row_height), |ui| {
                                    render_selectable_line(
                                        ui,
                                        vm.spans.as_ref(),
                                        &vm.content,
                                        &vm.tokens,
                                        vm.is_current_match,
                                        &config,
                                        state.view_settings,
                                        vm.is_selected,
                                        true,
                                    )
                                })
                                .inner;
                            if resp.clicked() {
                                clicked_line_no = Some(vm.line_no);
                            }
                            attach_context_menu(
                                &resp,
                                vm.line_no,
                                &vm.content,
                                &vm.plain,
                                &mut detail_to,
                                &mut copy_text,
                                &mut bookmark_line_no,
                            );
                        },
                    );

                    if scroll_to == Some(vm.line_no) {
                        rendered_target_line = Some(vm.line_no);
                        row.scroll_to_me(Some(egui::Align::Center));
                    }
                    line_no += 1;
                }

                // Fold this frame's real row heights into the estimate,
                // directly on the already-resolved cache store.
                let rows_rendered = line_no - first_line;
                if rows_rendered > 0 {
                    let avg = (ui.cursor().top() - rows_top) / rows_rendered as f32;
                    if avg.is_finite() && avg >= 1.0 {
                        cache_store.wrapped_row_height_est =
                            Some(est * WRAPPED_EST_SMOOTHING + avg * (1.0 - WRAPPED_EST_SMOOTHING));
                    }
                }

                // `line_no` is one past the last rendered line, so it is
                // already the exclusive end of the visible range.
                visible = Some((first_visible - 1) as usize..(line_no - 1) as usize);

                // Trailing spacer stands in for every row below the window,
                // keeping the scrollbar proportional to the whole file.
                let remaining = total - (line_no - 1);
                ui.add_space(remaining as f32 * est);
            });

        self.last_visible = visible;
        scroll_strategy.resolve_after_render(state, scroll_to, rendered_target_line);
        let elapsed = started.elapsed().as_secs_f32() * 1000.0;
        if elapsed > SCROLL_LATENCY_TARGET_MS {
            state.debug_log.warn(format!(
                "[LatencyRegression][Scroll] {:.1}ms > {:.1}ms",
                elapsed, SCROLL_LATENCY_TARGET_MS
            ));
        }
        self.apply_row_actions(
            state,
            ui.ctx(),
            clicked_line_no,
            detail_to,
            copy_text,
            bookmark_line_no,
        );
    }

    #[expect(clippy::too_many_lines, reason = "legacy")]
    fn show_search_results(&mut self, ui: &mut egui::Ui, state: &mut AppState) {
        // DSL results take precedence when present.
        let has_dsl = state
            .active()
            .map(|f| !f.query_rows.is_empty())
            .unwrap_or(false);
        if has_dsl {
            self.show_dsl_results(ui, state);
            return;
        }

        // Build a flat (line_no, is_match, content) list from either the
        // context-expanded result or the plain match list. This keeps the
        // renderer simple — no per-block headers, no extra "lines X-Y"
        // separators that read like duplicate line numbers.
        //
        // The list is cached per content revision (item 13): rebuilding it
        // with a String clone per result EVERY frame made scrolling
        // collapse beyond ~100k results (S-3).
        let Some(cache_store) = self.cache_store_mut(state) else {
            return;
        };
        let rows: Arc<Vec<ResultRow>> = match state.active() {
            Some(file) => cache_store.results_rows(results_rows_key(file), || {
                if let Some(ex) = &file.search_context {
                    ex.blocks
                        .iter()
                        .flat_map(|b| b.lines.iter())
                        .map(|l| (l.line_number(), l.is_match, l.content.clone()))
                        .collect()
                } else {
                    file.search_matches
                        .iter()
                        .map(|m| (m.line_number(), true, m.line_content.clone()))
                        .collect()
                }
            }),
            None => return,
        };
        if rows.is_empty() {
            let searched = state.active().is_some_and(|f| f.search_scanned > 0);
            show_note(
                ui,
                if searched {
                    "No matches."
                } else {
                    "No results yet. Search from the panel on the right."
                },
            );
            return;
        }

        let row_height = super::monospace_row_height(ui);
        ui.spacing_mut().item_spacing.y = 0.0;
        let config = state.render_config.clone();
        let total = rows.len();
        let digits = gutter_digits(
            state
                .active()
                .map(|f| f.domain.log_file.total_lines())
                .unwrap_or(0),
        );
        let selected = state.active().and_then(|f| f.ui.selected_line);
        // Compile the active filter ONCE per frame — `FilterStage`'s
        // convenience methods rebuild the regex per call, i.e. per visible
        // row (S-5).
        let active_filter: Option<rust_log_view::domain::filter_pipeline::CompiledFilter> =
            state.active().and_then(|f| {
                f.active_filter_idx
                    .and_then(|idx| f.applied_filters.get(idx))
                    .map(|af| af.stage.compile())
            });

        // The standing highlight patterns apply here too — the results view
        // is where most reading happens (R-8).
        let highlights: CompiledHighlights = self.compiled_highlights(state);
        let bookmarks: std::collections::BTreeSet<u64> = state
            .active()
            .map(|f| f.bookmarks.clone())
            .unwrap_or_default();

        let started = Instant::now();
        let mut jump_to: Option<u64> = None;
        let mut detail_to: Option<(u64, String)> = None;
        let mut copy_text: Option<String> = None;
        let mut bookmark_line_no: Option<u64> = None;

        egui::ScrollArea::both()
            .id_salt("search_results_scroll")
            .auto_shrink(false)
            .show_rows(ui, row_height, total, |ui, row_range| {
                for idx in row_range {
                    let (line_no, is_match, content) = &rows[idx];
                    let plain = content.clone();
                    let is_selected = selected == Some(*line_no);

                    // Build a LayoutJob: with per-word highlight when a filter
                    // is active, or plain rendering otherwise. The active-filter
                    // case routes through the presentation layer so the same
                    // `TokenKind::SearchMatch` → background mapping applies as
                    // in the LogView, keeping a single hand-off contract.
                    let job = if active_filter.is_some() || !highlights.is_empty() {
                        let ranges = active_filter
                            .as_ref()
                            .map(|kind| kind.find_match_ranges(content))
                            .unwrap_or_default();
                        let presenter =
                            build_line_presenter(ranges.to_vec(), Arc::clone(&highlights));
                        let tokens: Vec<VisualToken> = presenter
                            .present_tokens(content)
                            .into_iter()
                            .filter(|t| {
                                !matches!(t.token_kind, super::presentation::TokenKind::Text)
                            })
                            .collect();
                        let specs = super::tokens_to_highlight_specs(&tokens, false);
                        super::spans_to_layout_job_layered(
                            content,
                            &specs,
                            &config,
                            super::BadgeRenderContext {
                                view: state.view_settings,
                                is_focused_line: is_selected,
                            },
                            ui.ctx(),
                        )
                    } else {
                        let spans = render_line(content, &config);
                        super::spans_to_layout_job_with_badge_context(
                            &spans,
                            super::BadgeRenderContext {
                                view: state.view_settings,
                                is_focused_line: is_selected,
                            },
                            ui.ctx(),
                        )
                    };

                    // Bands follow the row, not the line number: results skip
                    // lines, and a band tied to the number would flicker.
                    show_row(
                        ui,
                        row_height,
                        false,
                        band_of(idx as u64 + 1),
                        is_selected,
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            let gutter = GutterView::show(
                                ui,
                                GutterRow {
                                    line_no: *line_no,
                                    hit: if *is_match {
                                        HitState::Hit
                                    } else {
                                        HitState::None
                                    },
                                    selected: is_selected,
                                    bookmarked: bookmarks.contains(line_no),
                                },
                                digits,
                                row_height,
                            );
                            if gutter.line_clicked {
                                jump_to = Some(*line_no);
                            }
                            if gutter.bookmark_toggled {
                                bookmark_line_no = Some(*line_no);
                            }
                            let resp =
                                ui.add(egui::Label::new(job).wrap_mode(egui::TextWrapMode::Extend));
                            attach_context_menu(
                                &resp,
                                *line_no,
                                content,
                                &plain,
                                &mut detail_to,
                                &mut copy_text,
                                &mut bookmark_line_no,
                            );
                        },
                    );
                }
            });

        let elapsed = started.elapsed().as_secs_f32() * 1000.0;
        if elapsed > SEARCH_LATENCY_TARGET_MS {
            state.debug_log.warn(format!(
                "[LatencyRegression][SearchRender] {:.1}ms > {:.1}ms",
                elapsed, SEARCH_LATENCY_TARGET_MS
            ));
        }
        if let Some(line) = jump_to
            && let Some(max_line) = state.active().map(|f| f.domain.log_file.total_lines())
        {
            let command = JumpCommand {
                raw_input: line.to_string(),
                max_line,
            };
            // dispatch_command applies CommandEffect::JumpToLine for us,
            // so we only need to forward the request.
            let _ = state.dispatch_command(CommandRequest::Jump(command));
        }
        if let Some(ln) = bookmark_line_no {
            state.dispatch(crate::app::Action::ToggleBookmark { line_no: Some(ln) });
        }
        if let Some((ln, c)) = detail_to {
            state.detail_window = Some((ln, c));
        }
        if let Some(text) = copy_text {
            ui.ctx().copy_text(text);
        }
    }

    #[expect(clippy::too_many_lines, reason = "legacy")]
    fn show_dsl_results(&mut self, ui: &mut egui::Ui, state: &mut AppState) {
        use rust_log_view::types::QueryValue;

        let (columns, rows): (Vec<String>, Vec<(u64, Vec<QueryValue>)>) = match state.active() {
            Some(file) => (
                file.query_columns.clone(),
                file.query_rows
                    .iter()
                    .map(|r| (r.line_number(), r.values.clone()))
                    .collect(),
            ),
            None => return,
        };

        let row_height = super::monospace_row_height(ui);
        let total = rows.len();
        let p = Palette::for_ui(ui);

        let col_widths: Vec<f32> = columns
            .iter()
            .map(|c| match c.as_str() {
                "lineNo" | "offset" | "byteLength" => 100.0,
                "raw" => 800.0,
                _ => 140.0,
            })
            .collect();

        let mut jump_to: Option<u64> = None;

        egui::ScrollArea::both()
            .id_salt("dsl_results_scroll")
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    for (col, &w) in columns.iter().zip(col_widths.iter()) {
                        ui.add_sized(
                            [w, row_height],
                            egui::Label::new(egui::RichText::new(col).monospace().color(p.ink_dim)),
                        );
                    }
                });
                ui.separator();

                egui::ScrollArea::vertical()
                    .id_salt("dsl_rows_scroll")
                    .auto_shrink(false)
                    .show_rows(ui, row_height, total, |ui, row_range| {
                        for idx in row_range {
                            let (line_no, values) = &rows[idx];
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                if ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new(format!("{:>8}", line_no))
                                                .monospace()
                                                .color(p.ink_dim),
                                        )
                                        .frame(false),
                                    )
                                    .on_hover_text("Go to this line in the log")
                                    .clicked()
                                {
                                    jump_to = Some(*line_no);
                                }
                                for (val, &w) in values.iter().zip(col_widths.iter()) {
                                    let (text, color) = format_query_value(val, p);
                                    ui.add_sized(
                                        [w, row_height],
                                        egui::Label::new(
                                            egui::RichText::new(text).monospace().color(color),
                                        )
                                        .truncate(),
                                    );
                                }
                            });
                        }
                    });
            });

        if let Some(line) = jump_to
            && let Some(max_line) = state.active().map(|f| f.domain.log_file.total_lines())
        {
            let command = JumpCommand {
                raw_input: line.to_string(),
                max_line,
            };
            // dispatch_command applies CommandEffect::JumpToLine for us,
            // so we only need to forward the request.
            let _ = state.dispatch_command(CommandRequest::Jump(command));
        }
    }

    #[expect(clippy::too_many_arguments, reason = "legacy")]
    fn apply_row_actions(
        &mut self,
        state: &mut AppState,
        ctx: &egui::Context,
        clicked_line: Option<u64>,
        detail_to: Option<(u64, String)>,
        copy_text: Option<String>,
        bookmark_line: Option<u64>,
    ) {
        if let Some(ln) = clicked_line
            && let Some(file) = state.active_mut()
        {
            file.ui.selected_line = Some(ln);
        }
        if let Some(ln) = bookmark_line {
            state.dispatch(crate::app::Action::ToggleBookmark { line_no: Some(ln) });
        }
        if let Some((ln, c)) = detail_to {
            state.detail_window = Some((ln, c));
        }
        if let Some(text) = copy_text {
            ctx.copy_text(text);
        }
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
mod tests {
    use super::*;

    #[test]
    fn rail_position_and_line_are_inverses() {
        let total = 40_000;
        for line in [1, 2, 20_000, 39_999, 40_000] {
            let y = rail_fraction(line, total) * 800.0;
            let back = rail_line_at(y, 800.0, total);
            // One rail pixel covers 50 lines here.
            assert!(back.abs_diff(line) <= 50, "{line} came back as {back}");
        }
    }

    #[test]
    fn rail_clicks_outside_the_rail_clamp_into_the_file() {
        assert_eq!(rail_line_at(-5.0, 800.0, 100), 1);
        assert_eq!(rail_line_at(900.0, 800.0, 100), 100);
        assert_eq!(rail_line_at(10.0, 0.0, 100), 1);
        assert_eq!(rail_line_at(10.0, 800.0, 0), 1);
    }

    #[test]
    fn rail_bins_keep_every_hit_and_never_overflow() {
        let bins = rail_bins([1, 1, 50, 100].into_iter(), 100, 10);
        assert_eq!(bins.iter().sum::<u32>(), 4);
        assert_eq!(bins[0], 2);
        assert_eq!(bins[9], 1);
        // A line past the recorded total (file grew mid-search) stays in range.
        assert_eq!(rail_bins([500].into_iter(), 100, 10)[9], 1);
        assert!(rail_bins([1].into_iter(), 100, 0).is_empty());
    }

    #[test]
    fn bands_travel_in_groups_tied_to_the_line_number() {
        let bands: Vec<bool> = (1..=7).map(band_of).collect();
        assert_eq!(bands, [false, false, false, true, true, true, false]);
    }

    #[test]
    fn the_number_column_grows_with_the_file_but_not_below_its_minimum() {
        assert_eq!(gutter_digits(12), GUTTER_MIN_DIGITS);
        assert_eq!(gutter_digits(1_234_567_890), 10);
    }
}
