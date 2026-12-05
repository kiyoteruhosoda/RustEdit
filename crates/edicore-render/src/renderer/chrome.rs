//! Painting around the text: corner, ruler, gutter, fold toggles and the overview.

use super::*;

impl Renderer {
    pub(super) fn paint_corner(&self, vp: &Viewport, target: &mut dyn RenderTarget) {
        let r = vp.corner_rect();
        if !r.is_empty() {
            target.fill_rect(r, self.theme.ruler_bg);
        }
    }

    /// Column-number ruler (spec §9.6). Follows horizontal scrolling.
    pub(super) fn paint_ruler(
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
    pub(super) fn paint_gutter(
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
    pub(super) fn paint_fold_toggle(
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
    pub(super) fn paint_overview(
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
}
