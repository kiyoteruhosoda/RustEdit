//! The gutter (line numbers, bookmarks, hit marks) and the geometry of the overview rail.

use super::*;

/// What the user did in one row's gutter this frame.
#[derive(Clone, Copy, Default)]
pub(super) struct GutterOutcome {
    pub(super) line_clicked: bool,
    pub(super) bookmark_toggled: bool,
}

/// How a line relates to the current search.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HitState {
    None,
    Hit,
    Current,
}

#[derive(Clone, Copy)]
pub(super) struct GutterRow {
    pub(super) line_no: u64,
    pub(super) hit: HitState,
    pub(super) selected: bool,
    pub(super) bookmarked: bool,
}

/// Digits the line-number column has to fit for a file of `total` rows.
pub(super) fn gutter_digits(total: u64) -> usize {
    total.to_string().len().max(GUTTER_MIN_DIGITS)
}

/// One painted widget per row rather than a row of buttons: a screen of log is
/// a hundred rows, and the column has to stay pixel-stable whatever the marks.
pub(super) struct GutterView;
impl GutterView {
    pub(super) fn show(
        ui: &mut egui::Ui,
        row: GutterRow,
        digits: usize,
        row_height: f32,
    ) -> GutterOutcome {
        let p = Palette::for_ui(ui);
        let font = egui::TextStyle::Monospace.resolve(ui.style());
        let char_width = ui.fonts_mut(|f| f.glyph_width(&font, '0'));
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
pub(super) fn show_row(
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

pub(super) fn band_of(line_no: u64) -> bool {
    (line_no.saturating_sub(1) / BAND_LINES) % 2 == 1
}

/// Line under height `y` of a rail `height` tall, for a file of `total` lines.
pub(super) fn rail_line_at(y: f32, height: f32, total: u64) -> u64 {
    if height <= 0.0 || total == 0 {
        return 1;
    }
    let fraction = (y / height).clamp(0.0, 1.0) as f64;
    ((fraction * total as f64) as u64 + 1).min(total)
}

/// Height on the rail of the start of `line_no`, as a fraction of the rail.
pub(super) fn rail_fraction(line_no: u64, total: u64) -> f32 {
    if total == 0 {
        return 0.0;
    }
    (line_no.saturating_sub(1) as f64 / total as f64) as f32
}

/// Count the hits falling in each of `bins` equal slices of the file.
pub(super) fn rail_bins(lines: impl Iterator<Item = u64>, total: u64, bins: usize) -> Vec<u32> {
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
