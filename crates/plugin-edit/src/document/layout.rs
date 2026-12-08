//! Layout: syncing with the view, the widest line and the horizontal scroll bar.

use super::*;

impl TextDocument {
    pub(super) fn sync_sources(&self, focused: bool) {
        let shared = self.shared.borrow();
        let selection = self
            .view
            .selection()
            .map(|(start, end)| Selection::Normal { start, end });
        shared.selection.set_selection(selection);
        shared.caret.set_carets(vec![RenderCaret {
            pos: self.view.caret_layout_pos(),
            primary: true,
            overwrite: self.view.overwrite(),
        }]);
        let blink_on = (self.last_activity.elapsed().as_millis() / BLINK_MS).is_multiple_of(2);
        shared.caret.set_blink_visible(focused && blink_on);
    }

    /// Font, wrapping and size as the window drawing it has them: wrapping
    /// is the window's own choice ([`crate::shared::WRAP_FLAG`]).
    pub(super) fn sync_layout(
        &mut self,
        ui: &egui::Ui,
        rect: egui::Rect,
        window: &desk_shell::WindowFlags,
    ) -> FontId {
        let (metrics, font) = metrics_for(ui);
        if self.view.viewport().metrics != metrics {
            self.view.set_metrics(metrics);
        }
        ui.fonts_mut(|fonts| self.shared.borrow_mut().measure_ambiguous(fonts, &font));
        let config = {
            let current = *self.view.snapshot().config();
            let shared = self.shared.borrow();
            shared.layout_config(shared.wraps_in(window), current.window_columns)
        };
        if *self.view.snapshot().config() != config {
            self.view.set_layout_config(config);
        }
        self.view.set_ruler_visible(false);
        // Whole rows only: a part-row at the bottom would count as visible and
        // leave the caret half cut off when typing on the last line.
        let line_height = self.view.viewport().metrics.line_height.max(1);
        // Lines wider than the window, and not wrapped: a scrollbar under
        // the text, which then has that much less height.
        self.hbar_shown = self.needs_hbar(rect.width() as i32);
        let bar = if self.hbar_shown { HSCROLL_HEIGHT } else { 0 };
        let rows = (rect.height() as i32 - bar).max(0) / line_height;
        self.view.resize(rect.width() as i32, rows * line_height);
        font
    }

    pub(super) fn forget_widest(&mut self) {
        self.widest_version = u64::MAX;
        self.widest_exact = false;
        self.widest_counted_at = None;
    }

    /// Columns in the widest row. Counting every row is cheap enough now and
    /// then, but not on every keystroke of a large file: in between, only the
    /// rows on screen (where the typing is) can make it wider.
    pub(super) fn widest_cols(&mut self) -> u32 {
        let snapshot = self.view.snapshot();
        let version = snapshot.layout_version();
        if version == self.widest_version && self.widest_exact {
            return self.widest;
        }
        let due = self
            .widest_counted_at
            .is_none_or(|at| at.elapsed() >= RECOUNT_WIDEST);
        if due {
            self.widest = snapshot
                .iter_rows()
                .map(|r| r.width_cols)
                .max()
                .unwrap_or(0);
            self.widest_version = version;
            self.widest_exact = true;
            self.widest_counted_at = Some(Instant::now());
        } else if version != self.widest_version {
            let rows = self.view.viewport().visible_rows(snapshot.row_count());
            let on_screen = snapshot
                .iter_rows_in(rows)
                .map(|r| r.width_cols)
                .max()
                .unwrap_or(0);
            self.widest = self.widest.max(on_screen);
            self.widest_version = version;
            self.widest_exact = false;
            // Come back for the exact count once the typing pauses.
            if let Some(ctx) = &self.shared.borrow().ctx {
                ctx.request_repaint_after(RECOUNT_WIDEST);
            }
        }
        self.widest
    }

    /// Columns that fit across the text area of a view `width` wide.
    pub(super) fn columns_across(&self, width: i32) -> u32 {
        let vp = self.view.viewport();
        let text = (width - vp.gutter_width - vp.overview_width).max(0);
        u32::try_from(text / vp.metrics.char_width.max(1)).unwrap_or(0)
    }

    pub(super) fn needs_hbar(&mut self, width: i32) -> bool {
        if self.view.snapshot().config().is_wrapped() {
            return false;
        }
        let across = self.columns_across(width);
        // One more than the widest line: the caret sits after its end.
        self.widest_cols() + 1 > across || self.view.viewport().scroll_col > 0
    }

    /// The scrollbar's track and thumb, in points from the view's top-left:
    /// `(track, thumb, content columns, columns showing)`.
    pub(super) fn hbar_geometry(&mut self) -> Option<(egui::Rect, egui::Rect, u32, u32)> {
        if !self.hbar_shown {
            return None;
        }
        let widest = self.widest_cols();
        let vp = self.view.viewport();
        let text = vp.text_area_rect();
        let track = egui::Rect::from_min_size(
            egui::pos2(text.x as f32, vp.height as f32),
            egui::vec2(text.w as f32, HSCROLL_HEIGHT as f32),
        );
        let across = vp.visible_column_capacity();
        let (x, w, content) = hbar_thumb(track.width(), widest + 1, across, vp.scroll_col);
        let thumb = egui::Rect::from_min_size(
            egui::pos2(track.left() + x, track.top()),
            egui::vec2(w, track.height()),
        );
        Some((track, thumb, content, across))
    }

    pub(super) fn scroll_to_column(&mut self, col: u32) {
        let now = self.view.viewport().scroll_col;
        let delta = i64::from(col) - i64::from(now);
        let delta = i32::try_from(delta).unwrap_or(if delta < 0 { i32::MIN } else { i32::MAX });
        if delta != 0 {
            self.view.scroll_columns(delta);
        }
    }

    /// A press or drag on the horizontal scrollbar. True when it took the
    /// pointer, so the text does not see it.
    pub(super) fn handle_hbar(&mut self, ui: &egui::Ui, at: egui::Pos2, press: bool) -> bool {
        let Some((track, thumb, content, across)) = self.hbar_geometry() else {
            self.dragging_hbar = None;
            return false;
        };
        if press {
            if !track.expand2(egui::vec2(0.0, 2.0)).contains(at) {
                self.dragging_hbar = None;
                return false;
            }
            if thumb.contains(at) {
                self.dragging_hbar = Some(Some((at.x, self.view.viewport().scroll_col)));
            } else {
                // The track either side of the thumb: a page that way.
                self.dragging_hbar = Some(None);
                let now = self.view.viewport().scroll_col;
                let page = across.saturating_sub(1).max(1);
                let col = if at.x < thumb.left() {
                    now.saturating_sub(page)
                } else {
                    (now + page).min(content.saturating_sub(across))
                };
                self.scroll_to_column(col);
            }
            return true;
        }
        let Some(grab) = self.dragging_hbar else {
            return false;
        };
        if !ui.input(|i| i.pointer.primary_down()) {
            self.dragging_hbar = None;
            return true;
        }
        if let Some((grab_x, start)) = grab {
            let col = hbar_column_for(
                at.x - grab_x,
                track.width(),
                thumb.width(),
                content,
                across,
                start,
            );
            self.scroll_to_column(col);
        }
        true
    }
}
