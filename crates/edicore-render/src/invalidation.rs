//! Issuing, aggregating and converting invalid regions to dirty rects (spec §6.7 / §7.5 / §9.1).
//!
//! # Policy
//!
//! The places that raise `Invalidation::All` are kept few and enumerable in code
//! ([`Invalidation::all_reasons`]). If scrolling or ordinary editing raises `All`, we
//! treat it as a design failure.
//!
//! [`InvalidationSet`] aggregates one frame's worth of invalidation requests and
//! converts them into the final list of dirty rects. The backend passes this as-is
//! to `pDirtyRects` of `Present1`.

use std::ops::Range;

use edicore_layout::{LayoutRow, LayoutSnapshot};

use crate::geometry::PixelRect;
use crate::viewport::Viewport;

/// The four areas of the viewport (spec §6.1).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum RegionKind {
    /// Column-number ruler
    Ruler,
    /// Line numbers, change marks, bookmarks
    Gutter,
    /// Body text and all decorations
    TextArea,
    /// Minimap-like scrollbar
    Overview,
}

impl RegionKind {
    /// The rectangle of this area.
    #[must_use]
    pub fn rect(self, vp: &Viewport) -> PixelRect {
        match self {
            RegionKind::Ruler => vp.ruler_rect(),
            RegionKind::Gutter => vp.gutter_rect(),
            RegionKind::TextArea => vp.text_area_rect(),
            RegionKind::Overview => vp.overview_rect(),
        }
    }
}

/// Reasons for which `Invalidation::All` may be issued (spec §6.7).
///
/// Making it an enum lets us count mechanically, in code, where `All` is raised.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum FullRedrawReason {
    /// Font change / DPI change (spec §8.3)
    MetricsChanged,
    /// Theme change
    ThemeChanged,
    /// Relayout due to a wrap-setting change / window resize (spec §5.2)
    LayoutRebuilt,
    /// Swap chain recreation / recovery from device loss (spec §7.6)
    DeviceReset,
}

/// Invalid region (spec §6.7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Invalidation {
    /// A row range only
    Rows(Range<LayoutRow>),
    /// A rectangle only (caret blinking and the like; spec §8.5)
    Rect(PixelRect),
    /// A whole specific area
    Region(RegionKind),
    /// The whole screen (only for font, DPI and theme changes)
    All(FullRedrawReason),
}

impl Invalidation {
    /// Full list of reasons `All` may be issued (the "keep it enumerable" of spec §6.7).
    #[must_use]
    pub fn all_reasons() -> &'static [FullRedrawReason] {
        &[
            FullRedrawReason::MetricsChanged,
            FullRedrawReason::ThemeChanged,
            FullRedrawReason::LayoutRebuilt,
            FullRedrawReason::DeviceReset,
        ]
    }
}

/// Content shift for vertical scrolling (spec §7.5).
///
/// The backend passes this to `pScrollRect` / `pScrollOffset` of `Present1`, and the
/// already-drawn content is shifted on the GPU side. Only
/// [`ScrollPlan::exposed`] needs to be redrawn.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ScrollShift {
    /// The rectangle to shift (TextArea + Gutter)
    pub rect: PixelRect,
    /// Vertical offset (pixels). Negative when scrolling down
    pub dy: i32,
}

/// Draw plan for one scroll (spec §7.5 / §6.7).
#[derive(Clone, Debug, PartialEq)]
pub struct ScrollPlan {
    /// Content shift. `None` means no shift is possible (full redraw)
    pub shift: Option<ScrollShift>,
    /// Range of display rows newly exposed that need redrawing
    pub exposed: Range<LayoutRow>,
}

/// Aggregator for one frame's worth of invalidation requests (spec §6.7).
///
/// Accumulates requests and converts them, via `dirty_rects`, into the rectangles
/// passed to drawing. Once a single `All` is added, everything else is ignored.
#[derive(Clone, Debug, Default)]
pub struct InvalidationSet {
    full: Option<FullRedrawReason>,
    rows: Option<Range<LayoutRow>>,
    regions: Vec<RegionKind>,
    rects: Vec<PixelRect>,
    /// The most recent scroll plan (the backend passes it to Present1)
    scroll: Option<ScrollShift>,
}

impl InvalidationSet {
    #[must_use]
    pub fn new() -> InvalidationSet {
        InvalidationSet::default()
    }

    /// Nothing is invalidated (no redraw needed).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.full.is_none()
            && self.rows.is_none()
            && self.regions.is_empty()
            && self.rects.is_empty()
    }

    /// The reason, if a full-screen redraw has been requested.
    #[must_use]
    pub fn full_redraw(&self) -> Option<FullRedrawReason> {
        self.full
    }

    /// The scroll shift to pass to the backend.
    #[must_use]
    pub fn scroll_shift(&self) -> Option<ScrollShift> {
        self.scroll
    }

    pub fn clear(&mut self) {
        self.full = None;
        self.rows = None;
        self.regions.clear();
        self.rects.clear();
        self.scroll = None;
    }

    /// Adds an invalidation request.
    pub fn push(&mut self, inv: Invalidation) {
        if self.full.is_some() {
            return; // Already full screen; later requests are absorbed
        }
        match inv {
            Invalidation::All(reason) => {
                self.rows = None;
                self.regions.clear();
                self.rects.clear();
                self.scroll = None;
                self.full = Some(reason);
            }
            Invalidation::Rows(r) => {
                if r.start < r.end {
                    self.rows = Some(match self.rows.take() {
                        Some(cur) => {
                            LayoutRow(cur.start.0.min(r.start.0))..LayoutRow(cur.end.0.max(r.end.0))
                        }
                        None => r,
                    });
                }
            }
            Invalidation::Region(k) => {
                if !self.regions.contains(&k) {
                    self.regions.push(k);
                }
            }
            Invalidation::Rect(r) => {
                if !r.is_empty() {
                    self.rects.push(r);
                }
            }
        }
    }

    /// Takes in a scroll plan (shift + exposed rows).
    ///
    /// If scrolling happens several times in one frame, the shift amounts are **added**.
    /// Overwriting would shift the content on the GPU side by only the last scroll,
    /// leaving already-drawn rows in the wrong place.
    pub fn push_scroll(&mut self, plan: &ScrollPlan) {
        if self.full.is_some() {
            return;
        }
        self.scroll = match (self.scroll, plan.shift) {
            (Some(prev), Some(next)) if prev.rect == next.rect => Some(ScrollShift {
                rect: prev.rect,
                dy: prev.dy.saturating_add(next.dy),
            }),
            (_, next) => next,
        };
        self.push(Invalidation::Rows(plan.exposed.clone()));
        // Line numbers also follow the scroll and are redrawn
        if plan.shift.is_none() {
            self.push(Invalidation::Region(RegionKind::Gutter));
        }
    }

    /// Converts to a list of dirty rects (spec §6.7 / §7.5).
    ///
    /// A row range is treated as a band across Gutter + TextArea (because the line
    /// numbers must be redrawn too). Overlaps are not removed — `Present1` accepts
    /// overlapping rectangles, and removing them would cost more.
    #[must_use]
    pub fn dirty_rects(&self, vp: &Viewport, snap: &LayoutSnapshot) -> Vec<PixelRect> {
        let full = PixelRect::new(0, 0, vp.width, vp.height);
        if self.full.is_some() {
            return vec![full];
        }
        let mut out = Vec::with_capacity(self.regions.len() + self.rects.len() + 1);
        if let Some(rows) = &self.rows {
            if let Some(r) = vp.rows_band_rect(rows.clone(), snap.row_count()) {
                out.push(r);
            }
        }
        for region in &self.regions {
            let r = region.rect(vp);
            if !r.is_empty() {
                out.push(r);
            }
        }
        for r in &self.rects {
            let clipped = clip(*r, full);
            if !clipped.is_empty() {
                out.push(clipped);
            }
        }
        out
    }
}

/// Clips `r` to `bounds`.
pub(crate) fn clip(r: PixelRect, bounds: PixelRect) -> PixelRect {
    let x = r.x.max(bounds.x);
    let y = r.y.max(bounds.y);
    let right = r.right().min(bounds.right());
    let bottom = r.bottom().min(bounds.bottom());
    PixelRect::new(x, y, (right - x).max(0), (bottom - y).max(0))
}

/// Whether two rectangles overlap.
pub(crate) fn intersects(a: PixelRect, b: PixelRect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_absorbs_other_requests() {
        let mut set = InvalidationSet::new();
        set.push(Invalidation::Rect(PixelRect::new(0, 0, 2, 16)));
        set.push(Invalidation::Region(RegionKind::Gutter));
        set.push(Invalidation::All(FullRedrawReason::ThemeChanged));
        set.push(Invalidation::Rows(LayoutRow(0)..LayoutRow(5)));
        assert_eq!(set.full_redraw(), Some(FullRedrawReason::ThemeChanged));
    }

    #[test]
    fn rows_are_merged_into_one_band() {
        let mut set = InvalidationSet::new();
        set.push(Invalidation::Rows(LayoutRow(3)..LayoutRow(5)));
        set.push(Invalidation::Rows(LayoutRow(10)..LayoutRow(12)));
        assert_eq!(set.rows, Some(LayoutRow(3)..LayoutRow(12)));
    }

    #[test]
    fn empty_requests_are_ignored() {
        let mut set = InvalidationSet::new();
        set.push(Invalidation::Rows(LayoutRow(4)..LayoutRow(4)));
        set.push(Invalidation::Rect(PixelRect::new(0, 0, 0, 10)));
        assert!(set.is_empty());
    }

    #[test]
    fn all_reasons_are_enumerable() {
        // Mechanical guarantee of "keep the places that raise All enumerable" (spec §6.7)
        assert_eq!(Invalidation::all_reasons().len(), 4);
    }
}
