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

mod chrome;
mod text;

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
