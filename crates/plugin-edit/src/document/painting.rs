//! Painting the text, the horizontal bar and the IME preedit.

use super::*;

impl TextDocument {
    pub(super) fn paint(&mut self, ui: &egui::Ui, rect: egui::Rect, font: FontId) {
        // The engine works out what changed for the benefit of Direct2D. egui
        // repaints from scratch, so that bookkeeping is simply dropped.
        let _ = self.view.take_invalidation();
        let params_line = self.view.caret().pos.line;
        let params_col = self.view.caret_layout_pos().col;
        let snapshot = self.view.snapshot().clone();
        let mut shared = self.shared.borrow_mut();
        let palette = shared.palette();
        let params = FrameParams {
            active_line: Some(params_line),
            caret_col: Some(params_col),
            ..FrameParams::default()
        };
        let mut target = EguiTarget::new(
            ui.painter_at(rect),
            rect.min,
            font,
            self.view.viewport().metrics.line_height,
            palette.ink,
        );
        if shared.display.control_chars {
            target = target.show_control_chars(palette.warn);
        }
        shared
            .renderer()
            .render(&snapshot, self.view.viewport(), &params, &mut target);

        // Marks as density, the same as the log view: one mark a pixel would
        // turn the whole strip one colour on a busy search.
        let strip = self.view.viewport().overview_rect();
        let strip_rect = egui::Rect::from_min_size(
            rect.min + egui::vec2(strip.x as f32, strip.y as f32),
            egui::vec2(strip.w as f32, rect.height() - strip.y as f32),
        );
        let total = snapshot.row_count();
        let bins = shared.overview_bins(strip_rect.height() as usize, total);
        let painter = ui.painter_at(rect);
        painter.rect_filled(strip_rect, 0.0, palette.panel);
        let most = bins.iter().copied().max().unwrap_or(0);
        if most > 0 {
            let scale = ((most + 1) as f32).ln();
            let inner = strip_rect.shrink2(egui::vec2(2.0, 0.0));
            for (i, &count) in bins.iter().enumerate() {
                if count > 0 {
                    let strength = ((count + 1) as f32).ln() / scale;
                    let y = strip_rect.top() + i as f32;
                    painter.rect_filled(
                        egui::Rect::from_x_y_ranges(inner.x_range(), y..=y + 1.0),
                        0.0,
                        desk_ui::theme::with_alpha(palette.hit, (60.0 + 195.0 * strength) as u8),
                    );
                }
            }
        }
        if total > 0 {
            let vp = self.view.viewport();
            let height = strip_rect.height();
            let top = strip_rect.top() + vp.scroll_row as f32 / total as f32 * height;
            let shown = vp.visible_row_capacity() as f32 / total as f32 * height;
            let window = egui::Rect::from_x_y_ranges(
                strip_rect.x_range(),
                top..=(top + shown.max(8.0)).min(strip_rect.bottom()),
            )
            .shrink2(egui::vec2(1.0, 0.0));
            painter.rect_filled(window, 1.0, desk_ui::theme::with_alpha(palette.ink, 36));
            painter.rect_stroke(
                window,
                1.0,
                egui::Stroke::new(1.0_f32, desk_ui::theme::with_alpha(palette.ink, 150)),
                egui::StrokeKind::Inside,
            );
        }
    }

    pub(super) fn paint_hbar(&mut self, ui: &egui::Ui, rect: egui::Rect) {
        let Some((track, thumb, _, _)) = self.hbar_geometry() else {
            return;
        };
        let palette = self.shared.borrow().palette();
        let painter = ui.painter_at(rect);
        let offset = rect.min.to_vec2();
        // The whole strip, the corner under the line numbers included.
        let strip = egui::Rect::from_x_y_ranges(
            rect.left()..=rect.left() + track.right(),
            rect.top() + track.top()..=rect.top() + track.bottom(),
        );
        painter.rect_filled(strip, 0.0, palette.panel);
        let thumb = thumb.translate(offset).shrink2(egui::vec2(0.0, 2.0));
        let hot =
            self.dragging_hbar.is_some_and(|g| g.is_some()) || ui.rect_contains_pointer(thumb);
        let alpha = if hot { 150 } else { 80 };
        painter.rect_filled(thumb, 3.0, desk_ui::theme::with_alpha(palette.ink, alpha));
    }

    /// Text being composed is not in the document: it is drawn over the caret
    /// until the IME commits it.
    pub(super) fn paint_preedit(&self, ui: &egui::Ui, rect: egui::Rect, font: &FontId) {
        if self.preedit.is_empty() {
            return;
        }
        let palette = self.shared.borrow().palette();
        let line_height = self.view.viewport().metrics.line_height as f32;
        let at = rect.min + self.caret_offset();
        let galley = ui
            .painter()
            .layout_no_wrap(self.preedit.clone(), font.clone(), palette.ink);
        let area = egui::Rect::from_min_size(at, egui::vec2(galley.size().x, line_height));
        let painter = ui.painter_at(rect);
        painter.rect_filled(area, 0.0, palette.raised);
        painter.galley(at, galley, palette.ink);
        painter.hline(
            area.x_range(),
            area.bottom() - 1.0,
            egui::Stroke::new(1.0_f32, palette.accent),
        );
    }
}
