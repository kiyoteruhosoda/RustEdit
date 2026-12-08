//! The overview rail beside the log and pausing follow while the user scrolls.

use super::*;

impl LogView {
    /// The whole file at a glance: where the hits cluster, where the
    /// bookmarks are, and which part is on screen. Click or drag to go there.
    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub(super) fn show_rail(&mut self, ui: &mut egui::Ui, rect: Rect, state: &mut AppState) {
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

        let resp = ui.interact(
            rect,
            ui.scope_id().with("overview_rail"),
            Sense::click_and_drag(),
        );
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
    pub(super) fn update_follow_pause(&self, state: &mut AppState) {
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
}
