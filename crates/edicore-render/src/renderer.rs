//! Draw pipeline (spec §6.6).
//!
//! ```text
//! 1. Compute the row range `rows` to draw from the Viewport and the dirty rects
//! 2. Collect Decorations from each DecorationSource with collect()
//! 3. Bucket-sort by layer number (fixed at 6 layers)
//! 4. In layer order 0..=5, convert each Decoration into RenderTarget calls
//! 5. end(dirty_rects)  (the backend passes them to Present1)
//! ```
//!
//! Only layer 3 draws glyphs. The other layers draw only rectangles and lines (spec §6.2).
//!
//! The draw hot path does no per-frame allocation (E-17). The numeric strings for line
//! numbers and the ruler, the advance lists of glyph runs and the column break points
//! all reuse scratch buffers held by `Renderer`.

use std::ops::Range;
use std::sync::Arc;

use edicore_layout::{char_columns, Column, LayoutPos, LayoutRow, LayoutSnapshot, RowRef};
use edicore_text::LogicalLine;

use crate::decoration::{layer, Decoration, DecorationSource, LAYER_COUNT};
use crate::geometry::{LineKind, PixelPos, PixelRect, Rgba};
use crate::invalidation::{clip, intersects, InvalidationSet};
use crate::marks::{ChangeKind, FoldState, GutterMarks, OverviewMarkKind, OverviewMarks};
use crate::style::{ControlSymbol, SpanShape, TextDecoration, TextStyle};
use crate::target::{GlyphRun, RenderTarget};
use crate::viewport::Viewport;

/// Symbol drawn at the truncation point (E-21).
const TRUNCATION_MARKER: &str = " …[truncated]";

/// Draw color theme. Changing it raises `Invalidation::All` (spec §6.7).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Theme {
    pub background: Rgba,
    pub text: Rgba,
    pub gutter_bg: Rgba,
    pub gutter_fg: Rgba,
    pub gutter_active_fg: Rgba,
    /// Unsaved change mark (spec §9.2 / E-10)
    pub gutter_change_unsaved: Rgba,
    /// Saved change mark
    pub gutter_change_saved: Rgba,
    pub gutter_bookmark: Rgba,
    pub gutter_fold: Rgba,
    /// Marker for truncated drawing of huge lines (E-21).
    pub truncation_marker: Rgba,
    pub ruler_bg: Rgba,
    pub ruler_fg: Rgba,
    pub ruler_marker: Rgba,
    pub ruler_selection: Rgba,
    pub overview_bg: Rgba,
    /// Visible-range thumb of the Overview (E-9)
    pub overview_thumb: Rgba,
    pub overview_change: Rgba,
    pub overview_search: Rgba,
    pub overview_caret: Rgba,
    pub caret: Rgba,
    pub caret_secondary: Rgba,
    pub ime_underline: Rgba,
    pub bracket_match: Rgba,
}

impl Default for Theme {
    fn default() -> Theme {
        Theme {
            background: Rgba::rgb(255, 255, 255),
            text: Rgba::rgb(0, 0, 0),
            gutter_bg: Rgba::rgb(240, 240, 240),
            gutter_fg: Rgba::rgb(128, 128, 128),
            gutter_active_fg: Rgba::rgb(0, 0, 0),
            gutter_change_unsaved: Rgba::rgb(230, 145, 56),
            gutter_change_saved: Rgba::rgb(76, 175, 80),
            gutter_bookmark: Rgba::rgb(0, 122, 204),
            gutter_fold: Rgba::rgb(110, 110, 110),
            truncation_marker: Rgba::rgb(230, 160, 90),
            ruler_bg: Rgba::rgb(240, 240, 240),
            ruler_fg: Rgba::rgb(128, 128, 128),
            ruler_marker: Rgba::rgb(0, 0, 200),
            ruler_selection: Rgba::new(0, 0, 200, 48),
            overview_bg: Rgba::rgb(230, 230, 230),
            overview_thumb: Rgba::new(120, 120, 120, 90),
            overview_change: Rgba::rgb(230, 145, 56),
            overview_search: Rgba::rgb(240, 200, 60),
            overview_caret: Rgba::rgb(0, 0, 200),
            caret: Rgba::rgb(0, 0, 0),
            caret_secondary: Rgba::rgb(96, 96, 96),
            ime_underline: Rgba::rgb(0, 0, 0),
            bracket_match: Rgba::rgb(0, 128, 0),
        }
    }
}

/// Per-frame display state. Used only for drawing the ruler, gutter and Overview.
///
/// All body-text decorations come through `DecorationSource` (P4).
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameParams<'a> {
    /// Active logical line (line-number highlight; spec §9.2)
    pub active_line: Option<LogicalLine>,
    /// Caret column (ruler marker; spec §9.6)
    pub caret_col: Option<Column>,
    /// Selected column range (faint highlight on the ruler; spec §9.6)
    pub selected_cols: Option<(Column, Column)>,
    /// Gutter change marks, bookmarks and fold toggles (E-10)
    pub gutter_marks: Option<&'a GutterMarks>,
    /// Overview marks (E-9)
    pub overview_marks: Option<&'a OverviewMarks>,
}

/// Temporary buffers reused every frame (E-17).
#[derive(Default)]
struct Scratch {
    /// Advance list of a glyph run
    advances: Vec<i32>,
    /// Destination for stringifying line numbers and ruler numbers
    number: String,
    /// Column break points
    cuts: Vec<u32>,
}

impl Scratch {
    /// Writes `n` in decimal into `number` and returns that slice.
    /// Avoids a per-frame allocation from `to_string`.
    fn write_u32(&mut self, mut n: u32) -> &str {
        self.number.clear();
        if n == 0 {
            self.number.push('0');
            return &self.number;
        }
        let mut digits = [0u8; 10];
        let mut i = digits.len();
        while n > 0 {
            i -= 1;
            digits[i] = b'0' + u8::try_from(n % 10).unwrap_or(0);
            n /= 10;
        }
        for &d in &digits[i..] {
            self.number.push(char::from(d));
        }
        &self.number
    }
}

/// The renderer (spec §6).
///
/// It does not know what decorations "mean". It only interprets the three kinds of
/// `Decoration` (P4).
/// Features are added only by registering a `DecorationSource` with `add_source`, with
/// no change to this struct (spec §6.4 / M6 completion criteria).
pub struct Renderer {
    theme: Theme,
    sources: Vec<Arc<dyn DecorationSource + Sync>>,
    /// Reusable buffers for collect() (fixed at 6 layers)
    buckets: Vec<Vec<Decoration>>,
    scratch: Scratch,
}

impl Renderer {
    #[must_use]
    pub fn new(theme: Theme) -> Renderer {
        Renderer {
            theme,
            sources: Vec::new(),
            buckets: (0..LAYER_COUNT).map(|_| Vec::new()).collect(),
            scratch: Scratch::default(),
        }
    }

    #[must_use]
    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    /// Theme change. The caller must issue `Invalidation::All(ThemeChanged)`.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    /// Registers a `DecorationSource` (spec §6.4).
    pub fn add_source(&mut self, source: Arc<dyn DecorationSource + Sync>) {
        self.sources.push(source);
    }

    /// Sum of the versions of all registered sources. Used to decide on partial redraws.
    #[must_use]
    pub fn sources_version(&self) -> u64 {
        self.sources
            .iter()
            .fold(0u64, |acc, s| acc.wrapping_add(s.version()))
    }

    /// Full-screen draw (spec §6.6).
    pub fn render(
        &mut self,
        snap: &LayoutSnapshot,
        vp: &Viewport,
        params: &FrameParams<'_>,
        target: &mut dyn RenderTarget,
    ) {
        let full = PixelRect::new(0, 0, vp.width, vp.height);
        self.render_dirty(snap, vp, params, &[full], target);
    }

    /// Partial draw of the invalid regions only (spec §6.7 / §7.5 / E-6).
    ///
    /// A caret blink becomes an `InvalidationSet` of one rectangle, so only the rows and
    /// areas that intersect that rectangle are drawn.
    /// If the invalid region is empty, not a single command is issued.
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    pub fn render_invalidated(
        &mut self,
        snap: &LayoutSnapshot,
        vp: &Viewport,
        params: &FrameParams<'_>,
        invalidation: &InvalidationSet,
        target: &mut dyn RenderTarget,
    ) {
        let dirty = invalidation.dirty_rects(vp, snap);
        if dirty.is_empty() {
            return;
        }
        self.render_dirty(snap, vp, params, &dirty, target);
    }

    #[expect(clippy::too_many_arguments, reason = "legacy")]
    fn render_dirty(
        &mut self,
        snap: &LayoutSnapshot,
        vp: &Viewport,
        params: &FrameParams<'_>,
        dirty: &[PixelRect],
        target: &mut dyn RenderTarget,
    ) {
        target.begin();

        let bounds = bounding_rect(dirty);
        let rows = rows_intersecting(vp, snap, bounds);

        // Steps 2-3: collect and bucket by layer (equivalent to a counting sort)
        for bucket in &mut self.buckets {
            bucket.clear();
        }
        for source in &self.sources {
            let layer = usize::from(source.layer()).min(LAYER_COUNT - 1);
            source.collect(snap, rows.clone(), &mut self.buckets[layer]);
        }
        // Layer 3 is looked up per row, so stable-sort it by row number (E-17).
        // Since the sort is stable, "later wins" within the same row is preserved.
        self.buckets[usize::from(layer::TEXT)].sort_by_key(Decoration::row);

        // Take the scratch out temporarily to avoid conflicting borrows
        let mut scratch = std::mem::take(&mut self.scratch);

        if intersects(vp.corner_rect(), bounds) {
            self.paint_corner(vp, target);
        }
        if intersects(vp.ruler_rect(), bounds) {
            self.paint_ruler(vp, params, &mut scratch, target);
        }
        if intersects(vp.gutter_rect(), bounds) {
            self.paint_gutter(snap, vp, params, &rows, bounds, &mut scratch, target);
        }
        if intersects(vp.overview_rect(), bounds) {
            self.paint_overview(snap, vp, params, target);
        }
        if intersects(vp.text_area_rect(), bounds) {
            self.paint_text_area(snap, vp, &rows, bounds, &mut scratch, target);
        }

        self.scratch = scratch;
        target.end(dirty);
    }

    fn paint_corner(&self, vp: &Viewport, target: &mut dyn RenderTarget) {
        let r = vp.corner_rect();
        if !r.is_empty() {
            target.fill_rect(r, self.theme.ruler_bg);
        }
    }

    /// Column-number ruler (spec §9.6). Follows horizontal scrolling.
    fn paint_ruler(
        &self,
        vp: &Viewport,
        params: &FrameParams<'_>,
        scratch: &mut Scratch,
        target: &mut dyn RenderTarget,
    ) {
        let r = vp.ruler_rect();
        if r.is_empty() {
            return;
        }
        target.push_clip(r);
        target.fill_rect(r, self.theme.ruler_bg);

        let cw = vp.metrics.char_width.max(1);
        let visible_cols = u32::try_from(r.w / cw + 1).unwrap_or(0);

        // Faint highlight of the selected column range
        if let Some((s, e)) = params.selected_cols {
            let (s, e) = (s.0.min(e.0), s.0.max(e.0));
            if e > vp.scroll_col {
                let x0 = r.x + i32::try_from(s.saturating_sub(vp.scroll_col)).unwrap_or(0) * cw;
                let x1 = r.x + i32::try_from(e - vp.scroll_col).unwrap_or(0) * cw;
                target.fill_rect(
                    PixelRect::new(x0, r.y, x1 - x0, r.h),
                    self.theme.ruler_selection,
                );
            }
        }

        // Ticks: a short tick every 5 columns, a number every 10 (left edge of number = column)
        let style = TextStyle {
            fg: Some(self.theme.ruler_fg),
            ..TextStyle::default()
        };
        for i in 0..visible_cols {
            let col = vp.scroll_col + i;
            let x = r.x + i32::try_from(i).unwrap_or(0) * cw;
            if col != 0 && col % 10 == 0 {
                emit_ascii(scratch, col, cw, PixelPos { x, y: r.y }, &style, target);
            } else if col % 5 == 0 {
                target.draw_line(
                    PixelPos {
                        x,
                        y: r.y + r.h - 4,
                    },
                    PixelPos {
                        x,
                        y: r.y + r.h - 1,
                    },
                    self.theme.ruler_fg,
                    LineKind::Solid,
                );
            }
        }

        // Caret column marker (inverted rectangle)
        if let Some(col) = params.caret_col {
            if col.0 >= vp.scroll_col {
                let x = r.x + i32::try_from(col.0 - vp.scroll_col).unwrap_or(0) * cw;
                target.fill_rect(PixelRect::new(x, r.y, 2, r.h), self.theme.ruler_marker);
            }
        }
        target.pop_clip();
    }

    /// Line numbers and line marks (spec §9.2 / E-10).
    ///
    /// Shows logical line numbers, blank on the 2nd and later wrapped rows. Draws change
    /// marks, bookmarks and fold toggles in the mark band at the left edge.
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    fn paint_gutter(
        &self,
        snap: &LayoutSnapshot,
        vp: &Viewport,
        params: &FrameParams<'_>,
        rows: &Range<LayoutRow>,
        bounds: PixelRect,
        scratch: &mut Scratch,
        target: &mut dyn RenderTarget,
    ) {
        let r = vp.gutter_rect();
        if r.is_empty() {
            return;
        }
        let clipped = clip(r, bounds);
        if clipped.is_empty() {
            return;
        }
        target.push_clip(clipped);
        target.fill_rect(clipped, self.theme.gutter_bg);

        let cw = vp.metrics.char_width;
        let lh = vp.metrics.line_height;
        let mark_w = vp.gutter_mark_width();
        for row_no in rows.start.0..rows.end.0 {
            let Some(row) = snap.row(LayoutRow(row_no)) else {
                continue;
            };
            if row.wrap_index != 0 {
                continue; // Blank on the 2nd and later wrapped rows
            }
            let y = r.y + i32::try_from(row_no - vp.scroll_row).unwrap_or(0) * lh;

            // Line mark band (left edge of the Gutter)
            if let Some(mark) = params.gutter_marks.and_then(|m| m.get(row.source)) {
                if let Some(change) = mark.change {
                    let color = match change {
                        ChangeKind::Unsaved => self.theme.gutter_change_unsaved,
                        ChangeKind::Saved => self.theme.gutter_change_saved,
                    };
                    target.fill_rect(PixelRect::new(r.x, y, mark_w / 3, lh), color);
                }
                if mark.bookmark {
                    // A rectangle + notch lines instead of a pentagon (draw vocabulary is
                    // rectangles and line segments)
                    let bx = r.x + mark_w / 3 + 1;
                    let bw = mark_w - mark_w / 3 - 2;
                    target.fill_rect(
                        PixelRect::new(bx, y + 2, bw.max(1), lh - 4),
                        self.theme.gutter_bookmark,
                    );
                }
                if let Some(fold) = mark.fold {
                    self.paint_fold_toggle(vp, r.x + mark_w, y, fold, target);
                }
            }

            // Line number (right-aligned)
            let number = u32::try_from(u64::from(row.source.0) + 1).unwrap_or(u32::MAX);
            let digits = i32::try_from(decimal_digits(number)).unwrap_or(1);
            let x = r.x + r.w - vp.gutter_padding() - digits * cw;
            let active = params.active_line == Some(row.source);
            let style = TextStyle {
                fg: Some(if active {
                    self.theme.gutter_active_fg
                } else {
                    self.theme.gutter_fg
                }),
                ..TextStyle::default()
            };
            emit_ascii(scratch, number, cw, PixelPos { x, y }, &style, target);
        }
        target.pop_clip();
    }

    /// Fold toggle (E-10). Drawn with rectangles and line segments only.
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    fn paint_fold_toggle(
        &self,
        vp: &Viewport,
        x: i32,
        y: i32,
        fold: FoldState,
        target: &mut dyn RenderTarget,
    ) {
        let lh = vp.metrics.line_height;
        let size = (vp.metrics.char_width - 2).max(3);
        let top = y + (lh - size) / 2;
        let color = self.theme.gutter_fold;
        target.draw_rect(PixelRect::new(x, top, size, size), color, 1);
        let mid_y = top + size / 2;
        let mid_x = x + size / 2;
        // Horizontal bar (common to both states)
        target.draw_line(
            PixelPos { x: x + 2, y: mid_y },
            PixelPos {
                x: x + size - 2,
                y: mid_y,
            },
            color,
            LineKind::Solid,
        );
        if fold == FoldState::Collapsed {
            // Add a vertical bar to make a "+"
            target.draw_line(
                PixelPos {
                    x: mid_x,
                    y: top + 2,
                },
                PixelPos {
                    x: mid_x,
                    y: top + size - 2,
                },
                color,
                LineKind::Solid,
            );
        }
    }

    /// Overview (spec §6.1 / E-9). A minimap of search hits, changes and the caret.
    fn paint_overview(
        &self,
        snap: &LayoutSnapshot,
        vp: &Viewport,
        params: &FrameParams<'_>,
        target: &mut dyn RenderTarget,
    ) {
        let r = vp.overview_rect();
        if r.is_empty() {
            return;
        }
        target.push_clip(r);
        target.fill_rect(r, self.theme.overview_bg);

        let row_count = snap.row_count();
        // Visible-range thumb
        target.fill_rect(vp.overview_thumb_rect(row_count), self.theme.overview_thumb);

        if let Some(marks) = params.overview_marks {
            // Already sorted by kind, so the draw order is the stacking order
            for mark in marks.iter() {
                let y = vp.overview_y_of_row(mark.row, row_count);
                let (color, x, w) = match mark.kind {
                    OverviewMarkKind::Change => (self.theme.overview_change, r.x, (r.w / 3).max(1)),
                    OverviewMarkKind::SearchHit => {
                        (self.theme.overview_search, r.x + r.w / 3, (r.w / 3).max(1))
                    }
                    OverviewMarkKind::Caret => (self.theme.overview_caret, r.x, r.w),
                };
                target.fill_rect(PixelRect::new(x, y, w, 2), color);
            }
        }
        target.pop_clip();
    }

    /// TextArea: composited in the fixed layer order 0..=5 (spec §6.2).
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    fn paint_text_area(
        &self,
        snap: &LayoutSnapshot,
        vp: &Viewport,
        rows: &Range<LayoutRow>,
        bounds: PixelRect,
        scratch: &mut Scratch,
        target: &mut dyn RenderTarget,
    ) {
        let area = clip(vp.text_area_rect(), bounds);
        if area.is_empty() {
            return;
        }
        target.push_clip(area);

        // Layer 0: Background (built into the engine)
        target.fill_rect(area, self.theme.background);

        // Layer 1: LineBackground (whole-line background; full TextArea width)
        for dec in &self.buckets[usize::from(layer::LINE_BACKGROUND)] {
            if let Decoration::Line { row, style } = dec {
                if let Some(bg) = style.bg {
                    target.fill_rect(self.row_rect(vp, *row, &area), bg);
                }
            }
        }

        // Layer 2: Selection / search-hit background (column-range rectangles)
        for dec in &self.buckets[usize::from(layer::SELECTION)] {
            if let Decoration::Span {
                row, cols, style, ..
            } = dec
            {
                if let Some(bg) = style.bg {
                    target.fill_rect(self.span_rect(vp, *row, cols.clone()), bg);
                }
            }
        }

        // Layer 3: Text (body glyphs; this is the only layer that draws glyphs)
        let text_bucket = &self.buckets[usize::from(layer::TEXT)];
        for row_no in rows.start.0..rows.end.0 {
            if let Some(row) = snap.row(LayoutRow(row_no)) {
                // From the bucket sorted by ascending row, cut out only this row's entries
                let lo = text_bucket.partition_point(|d| d.row().0 < row_no);
                let hi = text_bucket.partition_point(|d| d.row().0 <= row_no);
                self.paint_text_row(
                    snap,
                    vp,
                    LayoutRow(row_no),
                    &row,
                    &text_bucket[lo..hi],
                    scratch,
                    target,
                );
            }
        }

        // Layer 4: Underlay (underlines, wavy lines, column guides, control-character
        // symbols; rectangles and lines only)
        for dec in &self.buckets[usize::from(layer::UNDERLAY)] {
            self.paint_underlay(vp, dec, target);
        }

        // Layer 5: Overlay (caret, IME, matching brackets)
        for dec in &self.buckets[usize::from(layer::OVERLAY)] {
            self.paint_overlay(vp, dec, target);
        }

        target.pop_clip();
    }

    /// Body glyphs of one display row (spec §6.2 layer 3).
    ///
    /// Switches the foreground style by layer-3 `Span` decorations (syntax highlighting
    /// etc.) and splits runs at tabs. Advances are only integer column × `char_width` (P3).
    #[expect(clippy::too_many_lines, clippy::too_many_arguments, reason = "legacy")]
    fn paint_text_row(
        &self,
        snap: &LayoutSnapshot,
        vp: &Viewport,
        row_no: LayoutRow,
        row: &RowRef<'_>,
        spans: &[Decoration],
        scratch: &mut Scratch,
        target: &mut dyn RenderTarget,
    ) {
        if row.text.is_empty() {
            return;
        }
        let base = TextStyle {
            fg: Some(self.theme.text),
            ..TextStyle::default()
        };

        // Collect the column break points (reusing scratch)
        scratch.cuts.clear();
        scratch.cuts.push(0);
        scratch.cuts.push(row.width_cols);
        for dec in spans {
            if let Decoration::Span { cols, .. } = dec {
                scratch.cuts.push(cols.start.0.min(row.width_cols));
                scratch.cuts.push(cols.end.0.min(row.width_cols));
            }
        }
        scratch.cuts.sort_unstable();
        scratch.cuts.dedup();

        let config = snap.config();
        let cuts = std::mem::take(&mut scratch.cuts);
        for w in cuts.windows(2) {
            let (c0, c1) = (w[0], w[1]);
            if c0 >= c1 {
                continue;
            }
            // The last span covering this segment wins (later wins)
            let style = spans
                .iter()
                .rev()
                .find_map(|d| match d {
                    Decoration::Span { cols, style, .. }
                        if cols.start.0 <= c0 && cols.end.0 >= c1 =>
                    {
                        Some(style)
                    }
                    _ => None,
                })
                .map_or(base, |s| {
                    let mut merged = *s;
                    if merged.fg.is_none() {
                        merged.fg = base.fg;
                    }
                    merged
                });

            let b0 = row.byte_of_col(Column(c0));
            let b1 = row.byte_of_col(Column(c1));
            if b0 >= b1 {
                continue;
            }
            // Split the run at tabs (tabs have no glyph)
            let seg = &row.text[b0..b1];
            let mut run_start = b0;
            for (i, ch) in seg.char_indices() {
                if ch == '\t' {
                    let abs = b0 + i;
                    self.emit_run(
                        vp,
                        row_no,
                        row,
                        run_start,
                        abs,
                        &style,
                        config.ambiguous,
                        scratch,
                        target,
                    );
                    run_start = abs + 1;
                }
            }
            self.emit_run(
                vp,
                row_no,
                row,
                run_start,
                b1,
                &style,
                config.ambiguous,
                scratch,
                target,
            );
        }
        scratch.cuts = cuts;

        if row.truncated {
            self.paint_truncation_marker(vp, row_no, row, scratch, target);
        }
    }

    /// Truncation marker (E-21).
    ///
    /// A line such as a 10 MB single line has its layout itself truncated at the first
    /// 1 MiB, so the screen no longer shows that "there is more". A symbol is drawn at the
    /// end of the row to make the truncation point visible. `Document` holds the full
    /// text, so search, the DSL and export are not affected by this marker.
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    fn paint_truncation_marker(
        &self,
        vp: &Viewport,
        row_no: LayoutRow,
        row: &RowRef<'_>,
        scratch: &mut Scratch,
        target: &mut dyn RenderTarget,
    ) {
        let cw = vp.metrics.char_width;
        let origin = vp.to_pixel(LayoutPos {
            row: row_no,
            col: Column(row.width_cols),
        });
        let style = TextStyle {
            fg: Some(self.theme.truncation_marker),
            ..TextStyle::default()
        };
        scratch.advances.clear();
        scratch
            .advances
            .extend(TRUNCATION_MARKER.chars().map(|_| cw));
        let run = GlyphRun {
            text: TRUNCATION_MARKER,
            advances: &scratch.advances,
        };
        target.draw_run(origin, &run, &style);
    }

    #[expect(clippy::too_many_arguments, reason = "legacy")]
    fn emit_run(
        &self,
        vp: &Viewport,
        row_no: LayoutRow,
        row: &RowRef<'_>,
        b0: usize,
        b1: usize,
        style: &TextStyle,
        ambiguous: edicore_layout::AmbiguousWidth,
        scratch: &mut Scratch,
        target: &mut dyn RenderTarget,
    ) {
        if b0 >= b1 {
            return;
        }
        let text = &row.text[b0..b1];
        if text.is_empty() {
            return;
        }
        let cw = vp.metrics.char_width;
        scratch.advances.clear();
        scratch.advances.extend(
            text.chars()
                .map(|ch| i32::try_from(char_columns(ch, ambiguous)).unwrap_or(0) * cw),
        );
        let origin = vp.to_pixel(LayoutPos {
            row: row_no,
            col: row.col_at(b0),
        });
        let run = GlyphRun {
            text,
            advances: &scratch.advances,
        };
        target.draw_run(origin, &run, style);
        // Underline/strikethrough (when included in a layer-3 Span decoration)
        if style.decoration != TextDecoration::None {
            let width: i32 = scratch.advances.iter().sum();
            self.draw_decoration_line(vp, origin, width, style, target);
        }
    }

    #[expect(clippy::too_many_arguments, reason = "legacy")]
    fn draw_decoration_line(
        &self,
        vp: &Viewport,
        origin: PixelPos,
        width: i32,
        style: &TextStyle,
        target: &mut dyn RenderTarget,
    ) {
        let color = style.fg.unwrap_or(self.theme.text);
        let lh = vp.metrics.line_height;
        let (y, kind) = match style.decoration {
            TextDecoration::Underline => (origin.y + lh - 1, LineKind::Solid),
            TextDecoration::Wave => (origin.y + lh - 1, LineKind::Wave),
            TextDecoration::Strike => (origin.y + lh / 2, LineKind::Solid),
            TextDecoration::DottedUnderline => (origin.y + lh - 1, LineKind::Dash),
            TextDecoration::DoubleUnderline => {
                // Double underline (the IME focused clause of spec §8.2)
                for dy in [lh - 1, lh - 3] {
                    target.draw_line(
                        PixelPos {
                            x: origin.x,
                            y: origin.y + dy,
                        },
                        PixelPos {
                            x: origin.x + width,
                            y: origin.y + dy,
                        },
                        color,
                        LineKind::Solid,
                    );
                }
                return;
            }
            TextDecoration::None => return,
        };
        target.draw_line(
            PixelPos { x: origin.x, y },
            PixelPos {
                x: origin.x + width,
                y,
            },
            color,
            kind,
        );
    }

    /// Layer 4: drawn with rectangles and lines only (spec §6.2 / §9.8).
    ///
    /// `SpanShape` states how to draw (E-19). The renderer does no geometric guessing.
    fn paint_underlay(&self, vp: &Viewport, dec: &Decoration, target: &mut dyn RenderTarget) {
        match dec {
            Decoration::Span {
                row,
                cols,
                style,
                shape,
            } => {
                let color = style.fg.unwrap_or(self.theme.text);
                match shape {
                    SpanShape::VerticalRule => {
                        let p = vp.to_pixel(LayoutPos {
                            row: *row,
                            col: cols.start,
                        });
                        target.draw_line(
                            p,
                            PixelPos {
                                x: p.x,
                                y: p.y + vp.metrics.line_height,
                            },
                            color,
                            LineKind::Solid,
                        );
                    }
                    SpanShape::DashedOutline => {
                        let rect = self.span_rect(vp, *row, cols.clone());
                        target.draw_rect(rect, style.bg.unwrap_or(color), 1);
                    }
                    SpanShape::Symbol(symbol) => {
                        let rect = self.span_rect(vp, *row, cols.clone());
                        paint_control_symbol(rect, *symbol, color, vp, target);
                    }
                    SpanShape::Fill => {
                        if style.decoration != TextDecoration::None {
                            let origin = vp.to_pixel(LayoutPos {
                                row: *row,
                                col: cols.start,
                            });
                            let width = i32::try_from(cols.end.0.saturating_sub(cols.start.0))
                                .unwrap_or(0)
                                * vp.metrics.char_width;
                            self.draw_decoration_line(vp, origin, width, style, target);
                        } else if let Some(bg) = style.bg {
                            target.fill_rect(self.span_rect(vp, *row, cols.clone()), bg);
                        }
                    }
                }
            }
            Decoration::Line { row, style } => {
                if let Some((color, kind)) = style.underline {
                    // 1px above the bottom of the row, full TextArea width (spec §9.5)
                    let area = vp.text_area_rect();
                    let rect = self.row_rect(vp, *row, &area);
                    let y = rect.y + vp.metrics.line_height - 1;
                    target.draw_line(
                        PixelPos { x: area.x, y },
                        PixelPos { x: area.right(), y },
                        color,
                        kind,
                    );
                }
            }
            // Single-point decorations emitted by layer-4 sources (such as the IME
            // composition caret). Dropping them would draw no marker at all, so they are
            // handled the same way.
            Decoration::Overlay { .. } => self.paint_overlay(vp, dec, target),
        }
    }

    /// Layer 5: caret, IME, matching brackets (spec §6.2 / §9.4).
    fn paint_overlay(&self, vp: &Viewport, dec: &Decoration, target: &mut dyn RenderTarget) {
        let Decoration::Overlay { row, col, kind } = dec else {
            return;
        };
        let p = vp.to_pixel(LayoutPos {
            row: *row,
            col: *col,
        });
        let lh = vp.metrics.line_height;
        let cw = vp.metrics.char_width;
        match kind {
            crate::style::OverlayKind::Caret { primary, overwrite } => {
                let color = if *primary {
                    self.theme.caret
                } else {
                    self.theme.caret_secondary
                };
                if *overwrite {
                    // Overwrite mode: rectangle of the 1 column below (translucent
                    // inversion is done in compositing)
                    target.fill_rect(
                        PixelRect::new(p.x, p.y, cw, lh),
                        Rgba::new(color.r, color.g, color.b, 128),
                    );
                } else {
                    // Insert mode: 2px-wide vertical line (DPI scaling is done by the backend)
                    target.fill_rect(PixelRect::new(p.x, p.y, 2, lh), color);
                }
            }
            crate::style::OverlayKind::ImeComposition { .. } => {
                let y = p.y + lh - 1;
                target.draw_line(
                    PixelPos { x: p.x, y },
                    PixelPos { x: p.x + cw, y },
                    self.theme.ime_underline,
                    LineKind::Solid,
                );
            }
            crate::style::OverlayKind::MatchingBracket => {
                target.draw_rect(
                    PixelRect::new(p.x, p.y, cw, lh),
                    self.theme.bracket_match,
                    1,
                );
            }
            crate::style::OverlayKind::DropMarker => {
                target.fill_rect(PixelRect::new(p.x, p.y, 2, lh), self.theme.caret);
            }
        }
    }

    fn row_rect(&self, vp: &Viewport, row: LayoutRow, area: &PixelRect) -> PixelRect {
        let p = vp.to_pixel(LayoutPos {
            row,
            col: Column(vp.scroll_col),
        });
        PixelRect::new(area.x, p.y, area.w, vp.metrics.line_height)
    }

    fn span_rect(&self, vp: &Viewport, row: LayoutRow, cols: Range<Column>) -> PixelRect {
        let p = vp.to_pixel(LayoutPos {
            row,
            col: cols.start,
        });
        let w = i32::try_from(cols.end.0.saturating_sub(cols.start.0)).unwrap_or(0)
            * vp.metrics.char_width;
        PixelRect::new(p.x, p.y, w, vp.metrics.line_height)
    }
}

/// Draws control-character visualization symbols with line segments and rectangles
/// (spec §9.8 / E-8).
///
/// Glyphs are not used in order to remove the font dependency. `rect` is the column
/// range × line height that the symbol occupies.
#[expect(clippy::too_many_lines, reason = "legacy")]
fn paint_control_symbol(
    rect: PixelRect,
    symbol: ControlSymbol,
    color: Rgba,
    vp: &Viewport,
    target: &mut dyn RenderTarget,
) {
    let lh = vp.metrics.line_height;
    let cw = vp.metrics.char_width.max(1);
    let w = if rect.w > 0 { rect.w } else { cw };
    let mid_y = rect.y + lh / 2;
    let line = |target: &mut dyn RenderTarget, x0: i32, y0: i32, x1: i32, y1: i32| {
        target.draw_line(
            PixelPos { x: x0, y: y0 },
            PixelPos { x: x1, y: y1 },
            color,
            LineKind::Solid,
        );
    };

    match symbol {
        ControlSymbol::Tab => {
            // Right arrow that stretches with the column width
            let x0 = rect.x + 1;
            let x1 = rect.x + w - 2;
            if x1 <= x0 {
                return;
            }
            line(target, x0, mid_y, x1, mid_y);
            line(target, x1 - 3, mid_y - 3, x1, mid_y);
            line(target, x1 - 3, mid_y + 3, x1, mid_y);
        }
        ControlSymbol::LineFeed => {
            // Down arrow (↓)
            let x = rect.x + w / 2;
            let y0 = rect.y + 3;
            let y1 = rect.y + lh - 3;
            line(target, x, y0, x, y1);
            line(target, x - 3, y1 - 3, x, y1);
            line(target, x + 3, y1 - 3, x, y1);
        }
        ControlSymbol::CarriageReturn => {
            // Left arrow (←)
            let x0 = rect.x + 1;
            let x1 = rect.x + w - 2;
            line(target, x0, mid_y, x1, mid_y);
            line(target, x0 + 3, mid_y - 3, x0, mid_y);
            line(target, x0 + 3, mid_y + 3, x0, mid_y);
        }
        ControlSymbol::CrLf => {
            // Return arrow (↵): comes down from the top right and exits to the left
            let x0 = rect.x + 1;
            let x1 = rect.x + w - 2;
            let top = rect.y + 3;
            line(target, x1, top, x1, mid_y);
            line(target, x0, mid_y, x1, mid_y);
            line(target, x0 + 3, mid_y - 3, x0, mid_y);
            line(target, x0 + 3, mid_y + 3, x0, mid_y);
        }
        ControlSymbol::OtherBreak => {
            // Other Unicode line breaks: dashed box
            target.draw_rect(
                PixelRect::new(rect.x + 1, rect.y + 2, w - 2, lh - 4),
                color,
                1,
            );
        }
        ControlSymbol::Eof => {
            // [EOF]: box + horizontal bar in the middle
            target.draw_rect(
                PixelRect::new(rect.x + 1, rect.y + 2, w - 2, lh - 4),
                color,
                1,
            );
            line(target, rect.x + 3, mid_y, rect.x + w - 4, mid_y);
        }
        ControlSymbol::HalfSpace => {
            // Middle dot
            target.fill_rect(PixelRect::new(rect.x + w / 2 - 1, mid_y - 1, 2, 2), color);
        }
        ControlSymbol::FullSpace => {
            // Dashed box only (the owner's choice). No middle dot, since it would be
            // confused with a half-width space
            let (x0, y0) = (rect.x + 1, rect.y + 3);
            let (x1, y1) = (rect.x + w - 2, rect.y + lh - 4);
            for (a, b) in [
                ((x0, y0), (x1, y0)),
                ((x0, y1), (x1, y1)),
                ((x0, y0), (x0, y1)),
                ((x1, y0), (x1, y1)),
            ] {
                target.draw_line(
                    PixelPos { x: a.0, y: a.1 },
                    PixelPos { x: b.0, y: b.1 },
                    color,
                    LineKind::Dash,
                );
            }
        }
    }
}

/// Draws an ASCII digit string without allocation (E-17).
#[expect(clippy::too_many_arguments, reason = "legacy")]
fn emit_ascii(
    scratch: &mut Scratch,
    value: u32,
    char_width: i32,
    origin: PixelPos,
    style: &TextStyle,
    target: &mut dyn RenderTarget,
) {
    let digits = decimal_digits(value) as usize;
    scratch.advances.clear();
    scratch.advances.resize(digits, char_width);
    let advances = std::mem::take(&mut scratch.advances);
    let text = scratch.write_u32(value);
    target.draw_run(
        origin,
        &GlyphRun {
            text,
            advances: &advances,
        },
        style,
    );
    scratch.advances = advances;
}

fn decimal_digits(mut n: u32) -> u32 {
    let mut d = 1;
    while n >= 10 {
        n /= 10;
        d += 1;
    }
    d
}

/// Bounding rectangle of a list of dirty rects.
fn bounding_rect(rects: &[PixelRect]) -> PixelRect {
    let mut it = rects.iter().filter(|r| !r.is_empty());
    let Some(first) = it.next() else {
        return PixelRect::new(0, 0, 0, 0);
    };
    let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.right(), first.bottom());
    for r in it {
        x0 = x0.min(r.x);
        y0 = y0.min(r.y);
        x1 = x1.max(r.right());
        y1 = y1.max(r.bottom());
    }
    PixelRect::new(x0, y0, x1 - x0, y1 - y0)
}

/// Display row range that intersects `bounds` (intersection with the visible range) (E-6).
fn rows_intersecting(vp: &Viewport, snap: &LayoutSnapshot, bounds: PixelRect) -> Range<LayoutRow> {
    let visible = vp.visible_rows(snap.row_count());
    let area = vp.text_area_rect();
    let lh = vp.metrics.line_height.max(1);
    let top = (bounds.y - area.y).max(0) / lh;
    let bottom = (bounds.bottom() - area.y + lh - 1).max(0) / lh;
    let start = visible
        .start
        .0
        .saturating_add(u32::try_from(top).unwrap_or(0))
        .min(visible.end.0);
    let end = visible
        .start
        .0
        .saturating_add(u32::try_from(bottom).unwrap_or(0))
        .clamp(start, visible.end.0);
    LayoutRow(start)..LayoutRow(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_u32_matches_to_string() {
        let mut s = Scratch::default();
        for n in [0u32, 1, 9, 10, 99, 100, 4_294_967_295] {
            assert_eq!(s.write_u32(n), n.to_string());
            assert_eq!(decimal_digits(n) as usize, n.to_string().len());
        }
    }

    #[test]
    fn bounding_rect_ignores_empty() {
        let b = bounding_rect(&[
            PixelRect::new(0, 0, 0, 0),
            PixelRect::new(10, 20, 5, 5),
            PixelRect::new(0, 0, 2, 2),
        ]);
        assert_eq!(b, PixelRect::new(0, 0, 15, 25));
    }
}
