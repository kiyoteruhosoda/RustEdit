//! `edicore` draws through [`RenderTarget`]; this backend paints with egui.
//! Plugin-provided decorations, the gutter and the overview all arrive here
//! the same way as they would on Direct2D.

use edicore_render::{GlyphRun, LineKind, PixelPos, PixelRect, RenderTarget, Rgba, TextStyle};
use egui::{Color32, FontId, Painter, Pos2, Rect, Stroke, Vec2, pos2};

pub struct EguiTarget {
    painter: Painter,
    origin: Vec2,
    font: FontId,
    line_height: i32,
    default_fg: Color32,
    clips: Vec<Rect>,
    base_clip: Rect,
    /// Colour for control characters drawn as symbols; `None` hides them.
    control_fg: Option<Color32>,
}

/// The Control Pictures symbol for a C0 control or DEL (`␀`, `␛`, `␡`).
pub fn control_picture(ch: char) -> Option<char> {
    match ch {
        '\u{0}'..='\u{1F}' => char::from_u32(0x2400 + ch as u32),
        '\u{7F}' => Some('\u{2421}'),
        _ => None,
    }
}

pub fn color(c: Rgba) -> Color32 {
    Color32::from_rgb(c.r, c.g, c.b).gamma_multiply_u8(c.a)
}

/// Back to the engine's colour type. `Color32` stores premultiplied channels;
/// only opaque colours pass through here, which is all the palette holds.
pub fn rgba(c: Color32) -> Rgba {
    Rgba::rgb(c.r(), c.g(), c.b())
}

impl EguiTarget {
    pub fn new(
        painter: Painter,
        origin: Pos2,
        font: FontId,
        line_height: i32,
        default_fg: Color32,
    ) -> Self {
        let base_clip = painter.clip_rect();
        Self {
            painter,
            origin: origin.to_vec2(),
            font,
            line_height,
            default_fg,
            clips: Vec::new(),
            base_clip,
            control_fg: None,
        }
    }

    /// Draw control characters as symbols in this colour.
    pub fn show_control_chars(mut self, fg: Color32) -> Self {
        self.control_fg = Some(fg);
        self
    }

    fn rect(&self, r: PixelRect) -> Rect {
        Rect::from_min_size(
            pos2(r.x as f32, r.y as f32) + self.origin,
            egui::vec2(r.w as f32, r.h as f32),
        )
    }

    fn pos(&self, p: PixelPos) -> Pos2 {
        pos2(p.x as f32, p.y as f32) + self.origin
    }

    fn paint_text(&self, x: f32, y: f32, text: &str, fg: Color32) {
        self.painter.text(
            pos2(x, y),
            egui::Align2::LEFT_TOP,
            text,
            self.font.clone(),
            fg,
        );
    }
}

impl RenderTarget for EguiTarget {
    fn begin(&mut self) {}

    fn end(&mut self, _dirty: &[PixelRect]) {}

    fn fill_rect(&mut self, r: PixelRect, c: Rgba) {
        self.painter.rect_filled(self.rect(r), 0.0, color(c));
    }

    fn draw_rect(&mut self, r: PixelRect, c: Rgba, width: i32) {
        self.painter.rect_stroke(
            self.rect(r),
            0.0,
            Stroke::new(width as f32, color(c)),
            egui::StrokeKind::Inside,
        );
    }

    fn draw_line(&mut self, a: PixelPos, b: PixelPos, c: Rgba, kind: LineKind) {
        let stroke = Stroke::new(1.0_f32, color(c));
        let points = [self.pos(a), self.pos(b)];
        match kind {
            LineKind::Solid | LineKind::Wave => {
                self.painter.line_segment(points, stroke);
            }
            LineKind::Dash => {
                self.painter
                    .add(egui::Shape::dashed_line(&points, stroke, 3.0, 3.0));
            }
        }
    }

    /// The engine owns the grid: glyphs go where the advances say. Stretches
    /// whose advances match the font are laid out as one piece, which is
    /// nearly all text and far cheaper than a layout per character.
    fn draw_run(&mut self, origin: PixelPos, run: &GlyphRun<'_>, style: &TextStyle) {
        if let Some(bg) = style.bg {
            let width: i32 = run.advances.iter().sum();
            self.fill_rect(
                PixelRect::new(origin.x, origin.y, width, self.line_height),
                bg,
            );
        }
        let fg = style.fg.map_or(self.default_fg, color);
        let top = self.pos(origin);
        let row_height = self.painter.ctx().fonts_mut(|f| f.row_height(&self.font));
        let y = top.y + ((self.line_height as f32 - row_height) / 2.0).floor();

        let mut x = top.x;
        let mut piece = String::new();
        let mut piece_x = x;
        for (ch, &advance) in run.text.chars().zip(run.advances) {
            let natural = self
                .painter
                .ctx()
                .fonts_mut(|f| f.glyph_width(&self.font, ch));
            let drawable = !ch.is_control();
            if drawable && (natural - advance as f32).abs() < 0.5 {
                piece.push(ch);
            } else {
                if !piece.is_empty() {
                    self.paint_text(piece_x, y, &piece, fg);
                    piece.clear();
                }
                if drawable {
                    self.paint_text(x, y, ch.encode_utf8(&mut [0u8; 4]), fg);
                } else if let (Some(control_fg), Some(symbol)) =
                    (self.control_fg, control_picture(ch))
                {
                    self.paint_text(x, y, symbol.encode_utf8(&mut [0u8; 4]), control_fg);
                }
                piece_x = x + advance as f32;
            }
            x += advance as f32;
        }
        if !piece.is_empty() {
            self.paint_text(piece_x, y, &piece, fg);
        }
    }

    fn push_clip(&mut self, r: PixelRect) {
        let current = self.clips.last().copied().unwrap_or(self.base_clip);
        let next = current.intersect(self.rect(r));
        self.clips.push(next);
        self.painter.set_clip_rect(next);
    }

    fn pop_clip(&mut self) {
        self.clips.pop();
        let current = self.clips.last().copied().unwrap_or(self.base_clip);
        self.painter.set_clip_rect(current);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_map_to_their_pictures() {
        assert_eq!(control_picture('\u{0}'), Some('␀'));
        assert_eq!(control_picture('\u{1B}'), Some('␛'));
        assert_eq!(control_picture('\u{7F}'), Some('␡'));
        assert_eq!(control_picture('a'), None);
        assert_eq!(control_picture('\t'), Some('␉'));
    }
}
