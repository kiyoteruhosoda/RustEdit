//! Viewport — area layout, scrolling and coordinate conversion (spec §6.1 / §3.3 / §8.4).

use std::ops::Range;

use edicore_layout::{Column, FontMetrics, LayoutPos, LayoutRow, LayoutSnapshot};

use crate::geometry::{ClientPos, PixelPos, PixelRect};
use crate::invalidation::{ScrollPlan, ScrollShift};

/// Left/right padding of the Gutter. Width computation (`gutter_width_for`) and the
/// right-aligned drawing of line numbers share the same value (prevents drift from
/// defining it twice).
pub(crate) fn gutter_padding_for(metrics: FontMetrics) -> i32 {
    metrics.char_width / 2
}

/// Width used for the mark band in the Gutter (change marks, bookmarks, folding) (E-10).
pub(crate) fn gutter_mark_width_for(metrics: FontMetrics) -> i32 {
    metrics.char_width
}

/// Width of the line-number area (spec §9.2).
/// `gutter_width = max(min_digits, digits(line_count)) * char_width + padding * 2 + mark_width`
/// (padding is fixed at `char_width / 2`; mark_width is the change-mark band)
#[must_use]
pub fn gutter_width_for(line_count: u32, metrics: FontMetrics, min_digits: u32) -> i32 {
    let digits = decimal_digits(line_count.max(1)).max(min_digits);
    i32::try_from(digits).unwrap_or(i32::MAX) * metrics.char_width
        + gutter_padding_for(metrics) * 2
        + gutter_mark_width_for(metrics)
}

fn decimal_digits(mut n: u32) -> u32 {
    let mut d = 1;
    while n >= 10 {
        n /= 10;
        d += 1;
    }
    d
}

/// Viewport. Holds the split into four areas and the scroll state (spec §6.1).
///
/// The scroll position always snaps to whole rows/columns (spec §8.4).
/// Fractions are never mixed into layout computation (P3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Viewport {
    /// Width of the client area (physical pixels)
    pub width: i32,
    /// Height of the client area (physical pixels)
    pub height: i32,
    /// Width of the line-number area
    pub gutter_width: i32,
    /// Ruler height (same as `line_height`; 0 hides it; spec §9.6)
    pub ruler_height: i32,
    /// Width of the Overview (scrollbar)
    pub overview_width: i32,
    /// Vertical scroll position (in display rows)
    pub scroll_row: u32,
    /// Horizontal scroll position (in columns)
    pub scroll_col: u32,
    pub metrics: FontMetrics,
}

impl Viewport {
    /// Left/right padding of the Gutter (same definition as `gutter_width_for`).
    pub(crate) fn gutter_padding(&self) -> i32 {
        gutter_padding_for(self.metrics)
    }

    /// Width of the Gutter's mark band.
    pub(crate) fn gutter_mark_width(&self) -> i32 {
        gutter_mark_width_for(self.metrics)
    }

    /// Corner (the intersection of Gutter × Ruler).
    #[must_use]
    pub fn corner_rect(&self) -> PixelRect {
        PixelRect::new(0, 0, self.gutter_width, self.ruler_height)
    }

    #[must_use]
    pub fn ruler_rect(&self) -> PixelRect {
        PixelRect::new(
            self.gutter_width,
            0,
            (self.width - self.gutter_width - self.overview_width).max(0),
            self.ruler_height,
        )
    }

    #[must_use]
    pub fn gutter_rect(&self) -> PixelRect {
        PixelRect::new(
            0,
            self.ruler_height,
            self.gutter_width,
            (self.height - self.ruler_height).max(0),
        )
    }

    #[must_use]
    pub fn text_area_rect(&self) -> PixelRect {
        PixelRect::new(
            self.gutter_width,
            self.ruler_height,
            (self.width - self.gutter_width - self.overview_width).max(0),
            (self.height - self.ruler_height).max(0),
        )
    }

    #[must_use]
    pub fn overview_rect(&self) -> PixelRect {
        PixelRect::new(
            self.width - self.overview_width,
            0,
            self.overview_width,
            self.height,
        )
    }

    /// Number of rows that fit in the TextArea (a partial row counts as one row).
    #[must_use]
    pub fn visible_row_capacity(&self) -> u32 {
        let h = self.text_area_rect().h.max(0);
        let lh = self.metrics.line_height.max(1);
        u32::try_from(h.div_euclid(lh) + i32::from(h.rem_euclid(lh) != 0)).unwrap_or(0)
    }

    /// Number of columns that fit in the TextArea (spec §5.2 / E-12).
    ///
    /// `WrapMode::WindowWidth` uses this value as its wrap column.
    #[must_use]
    pub fn visible_column_capacity(&self) -> u32 {
        let w = self.text_area_rect().w.max(0);
        let cw = self.metrics.char_width.max(1);
        u32::try_from(w / cw).unwrap_or(0)
    }

    /// Visible row range (step 1 of the draw pipeline; spec §6.6).
    #[must_use]
    pub fn visible_rows(&self, row_count: u32) -> Range<LayoutRow> {
        let start = self.scroll_row.min(row_count);
        let end = start
            .saturating_add(self.visible_row_capacity())
            .min(row_count);
        LayoutRow(start)..LayoutRow(end)
    }

    /// Converts a display-row range into a band rectangle across Gutter + TextArea (E-6).
    ///
    /// `None` if outside the visible range.
    #[must_use]
    pub fn rows_band_rect(&self, rows: Range<LayoutRow>, row_count: u32) -> Option<PixelRect> {
        let visible = self.visible_rows(row_count);
        let start = rows.start.0.max(visible.start.0);
        // Also repaint below the last row (past the end of the document)
        let end = rows.end.0.min(visible.end.0.max(visible.start.0));
        if start >= end {
            return None;
        }
        let lh = self.metrics.line_height;
        let area = self.text_area_rect();
        let y = area.y + i32::try_from(start - self.scroll_row).unwrap_or(0) * lh;
        let h = i32::try_from(end - start).unwrap_or(0) * lh;
        Some(PixelRect::new(
            0,
            y,
            (self.width - self.overview_width).max(0),
            h,
        ))
    }

    /// Decides the vertical scroll target and returns the shift + exposed-rows plan
    /// (spec §7.5 / E-6).
    ///
    /// If the distance is at least the number of visible rows, a content shift is
    /// pointless, so it becomes `shift: None` (redraw every visible row).
    #[must_use]
    pub fn plan_scroll_to_row(&self, new_row: u32, row_count: u32) -> ScrollPlan {
        let capacity = self.visible_row_capacity();
        let max_scroll = row_count.saturating_sub(1);
        let new_row = new_row.min(max_scroll);
        let old_row = self.scroll_row;
        if new_row == old_row {
            return ScrollPlan {
                shift: None,
                exposed: LayoutRow(0)..LayoutRow(0),
            };
        }
        let delta = i64::from(new_row) - i64::from(old_row);
        let lh = i64::from(self.metrics.line_height);
        let area = self.text_area_rect();
        // Shift the Gutter too (line numbers move by the same amount as the body)
        let band = PixelRect::new(0, area.y, (self.width - self.overview_width).max(0), area.h);

        if delta.unsigned_abs() >= u64::from(capacity) {
            let end = new_row.saturating_add(capacity).min(row_count);
            return ScrollPlan {
                shift: None,
                exposed: LayoutRow(new_row)..LayoutRow(end),
            };
        }

        let exposed = if delta > 0 {
            // Scrolling down: new rows are exposed at the bottom
            let start = old_row.saturating_add(capacity);
            let end = new_row.saturating_add(capacity).min(row_count);
            LayoutRow(start.min(end))..LayoutRow(end)
        } else {
            // Scrolling up: rows are exposed at the top
            LayoutRow(new_row)..LayoutRow(old_row.min(row_count))
        };

        ScrollPlan {
            shift: Some(ScrollShift {
                rect: band,
                dy: i32::try_from(-delta * lh).unwrap_or(0),
            }),
            exposed,
        }
    }

    /// Layout position → pixel position (top-left of the row). Applies the scroll offset
    /// (spec §3.3).
    ///
    /// Column → pixel conversion is always integer multiplication only (spec §3.2).
    #[must_use]
    pub fn to_pixel(&self, pos: LayoutPos) -> PixelPos {
        let area = self.text_area_rect();
        let rel_row = i64::from(pos.row.0) - i64::from(self.scroll_row);
        let rel_col = i64::from(pos.col.0) - i64::from(self.scroll_col);
        PixelPos {
            x: area.x + i32::try_from(rel_col).unwrap_or(0) * self.metrics.char_width,
            y: area.y + i32::try_from(rel_row).unwrap_or(0) * self.metrics.line_height,
        }
    }

    /// Client position → layout position (spec §3.3).
    ///
    /// The column is rounded to a **grapheme cluster boundary**. If the click is right of
    /// the cluster's center it goes to the next boundary, otherwise to the previous one.
    /// Full-width characters (2 columns) and tabs also behave as "past the glyph's
    /// center moves to the next". Positions outside the row are clamped.
    #[must_use]
    #[expect(clippy::excessive_nesting, reason = "legacy")]
    pub fn hit_test(&self, p: ClientPos, snap: &LayoutSnapshot) -> LayoutPos {
        let area = self.text_area_rect();
        let lh = self.metrics.line_height.max(1);
        let cw = self.metrics.char_width.max(1);

        let rel_y = (p.y - area.y).max(0);
        let row_i64 = i64::from(self.scroll_row) + i64::from(rel_y / lh);
        let max_row = i64::from(snap.row_count().saturating_sub(1));
        let row = LayoutRow(u32::try_from(row_i64.clamp(0, max_row)).unwrap_or(0));

        // Absolute pixel position from the TextArea's left edge (scroll applied)
        let px = (i64::from(p.x - area.x) + i64::from(self.scroll_col) * i64::from(cw)).max(0);
        let raw_col = u32::try_from(px / i64::from(cw)).unwrap_or(u32::MAX);

        let mut col = Column(raw_col);
        if let Some(r) = snap.row(row) {
            if raw_col >= r.width_cols {
                col = Column(r.width_cols); // Clamp to end of row
            } else {
                // Find the boundaries at both ends of the grapheme cluster containing the
                // clicked column, and round to the nearer side by comparing with its center
                let b0 = r.byte_of_col(Column(raw_col));
                let c0 = r.col_at(b0).0;
                let c1 = r.col_at(r.next_grapheme_boundary(b0)).0;
                col = if c1 > c0 {
                    let mid = (i64::from(c0) + i64::from(c1)) * i64::from(cw) / 2;
                    if px >= mid {
                        Column(c1)
                    } else {
                        Column(c0)
                    }
                } else {
                    Column(c0)
                };
            }
        }
        LayoutPos { row, col }
    }

    /// y coordinate within the Overview → display row (spec §6.1 / E-9).
    ///
    /// Used for jumping by clicking the minimap.
    #[must_use]
    pub fn overview_row_at(&self, y: i32, row_count: u32) -> LayoutRow {
        let r = self.overview_rect();
        if r.h <= 0 || row_count == 0 {
            return LayoutRow(0);
        }
        let rel = i64::from((y - r.y).clamp(0, r.h - 1));
        let row = rel * i64::from(row_count) / i64::from(r.h);
        LayoutRow(u32::try_from(row).unwrap_or(0).min(row_count - 1))
    }

    /// Display row → y coordinate within the Overview (spec §6.1 / E-9).
    #[must_use]
    pub fn overview_y_of_row(&self, row: LayoutRow, row_count: u32) -> i32 {
        let r = self.overview_rect();
        if row_count == 0 {
            return r.y;
        }
        let y = i64::from(row.0.min(row_count)) * i64::from(r.h) / i64::from(row_count);
        r.y + i32::try_from(y).unwrap_or(0)
    }

    /// The visible-range thumb on the Overview (spec §6.1 / E-9).
    #[must_use]
    pub fn overview_thumb_rect(&self, row_count: u32) -> PixelRect {
        let r = self.overview_rect();
        let visible = self.visible_rows(row_count);
        let top = self.overview_y_of_row(visible.start, row_count);
        let bottom = self.overview_y_of_row(visible.end, row_count);
        PixelRect::new(r.x, top, r.w, (bottom - top).max(2))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vp() -> Viewport {
        Viewport {
            width: 640,
            height: 480,
            gutter_width: 40,
            ruler_height: 16,
            overview_width: 12,
            scroll_row: 0,
            scroll_col: 0,
            metrics: FontMetrics::headless(),
        }
    }

    #[test]
    fn gutter_width_grows_with_digits() {
        let m = FontMetrics::headless(); // char_width 8 → padding 4, mark 8
        assert_eq!(gutter_width_for(9, m, 1), 8 + 8 + 8); // 1 digit
        assert_eq!(gutter_width_for(100, m, 1), 3 * 8 + 8 + 8);
        assert_eq!(gutter_width_for(5, m, 4), 4 * 8 + 8 + 8); // min_digits
    }

    #[test]
    fn regions_tile_the_client_area() {
        let vp = vp();
        let text = vp.text_area_rect();
        assert_eq!(text.x, 40);
        assert_eq!(text.y, 16);
        assert_eq!(text.right(), 640 - 12);
        assert_eq!(text.bottom(), 480);
        assert_eq!(vp.overview_rect().right(), 640);
    }

    #[test]
    fn visible_capacity_counts_partial_rows() {
        let mut v = vp();
        // (480-16)/16 = exactly 29 rows
        assert_eq!(v.visible_row_capacity(), 29);
        v.height = 481;
        assert_eq!(v.visible_row_capacity(), 30); // a partial row counts as 1
                                                  // columns: (640-40-12)/8 = 73
        assert_eq!(vp().visible_column_capacity(), 73);
    }

    /// E-6: a small scroll only needs a shift + exposed rows.
    #[test]
    fn small_scroll_produces_shift_and_exposed_rows() {
        let v = vp(); // capacity 29
        let plan = v.plan_scroll_to_row(3, 1000);
        let shift = plan.shift.expect("shift possible");
        assert_eq!(shift.dy, -3 * 16);
        assert_eq!(plan.exposed, LayoutRow(29)..LayoutRow(32));

        // Scrolling up
        let mut up = vp();
        up.scroll_row = 10;
        let plan = up.plan_scroll_to_row(7, 1000);
        assert_eq!(plan.shift.expect("shift possible").dy, 3 * 16);
        assert_eq!(plan.exposed, LayoutRow(7)..LayoutRow(10));
    }

    /// Scrolling by a screen or more makes a shift pointless.
    #[test]
    fn large_scroll_has_no_shift() {
        let v = vp();
        let plan = v.plan_scroll_to_row(500, 1000);
        assert!(plan.shift.is_none());
        assert_eq!(plan.exposed, LayoutRow(500)..LayoutRow(529));
    }

    #[test]
    fn scroll_to_same_row_is_noop() {
        let plan = vp().plan_scroll_to_row(0, 1000);
        assert!(plan.shift.is_none());
        assert_eq!(plan.exposed.start, plan.exposed.end);
    }

    #[test]
    fn rows_band_covers_gutter_and_text() {
        let v = vp();
        let band = v
            .rows_band_rect(LayoutRow(2)..LayoutRow(4), 1000)
            .expect("band");
        assert_eq!(band.x, 0);
        assert_eq!(band.y, 16 + 2 * 16);
        assert_eq!(band.h, 2 * 16);
        assert_eq!(band.right(), 640 - 12); // Overview is not included
        assert!(v
            .rows_band_rect(LayoutRow(900)..LayoutRow(901), 1000)
            .is_none());
    }

    /// E-9: minimap positions correspond to document positions.
    #[test]
    fn overview_maps_rows_to_pixels_and_back() {
        let v = vp();
        for row in [0u32, 1, 499, 999] {
            let y = v.overview_y_of_row(LayoutRow(row), 1000);
            let back = v.overview_row_at(y, 1000);
            // 1 row is less than 480/1000 px so they do not match exactly, but
            // the round-trip error stays within 1000/480 rows
            assert!(
                back.0.abs_diff(row) <= 1000 / 480 + 1,
                "row {row} → y {y} → {back:?}"
            );
        }
        let thumb = v.overview_thumb_rect(1000);
        assert!(thumb.h >= 2);
        assert_eq!(thumb.x, v.overview_rect().x);
    }
}
