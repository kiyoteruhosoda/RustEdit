//! The `RenderTarget` trait and a recording implementation (spec §6.5 / §11.1).

use crate::geometry::{LineKind, PixelPos, PixelRect, Rgba};
use crate::style::TextStyle;

/// A glyph run that assumes a monospace grid.
///
/// The advances are already computed from columns by the caller (Renderer) (spec §6.5).
/// The backend uses these advances **as-is** and must not apply font-specific advances,
/// kerning or ligatures (spec §7.2).
///
/// It **borrows** the string and the advance list. Previously it held `Box<str>` /
/// `Box<[i32]>`, which caused one allocation per visible row × span every frame
/// (E-17). The renderer lends the row's string as-is, and the advances reuse a scratch
/// buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlyphRun<'a> {
    pub text: &'a str,
    /// Advance of each character (pixels). Same number of elements as `text.chars()`.
    pub advances: &'a [i32],
}

/// Abstraction of the draw backend (spec §6.5).
///
/// `edicore-d2d` implements it with Direct2D/DirectWrite. In tests,
/// [`RecordingTarget`] is plugged in.
pub trait RenderTarget {
    fn begin(&mut self);
    fn end(&mut self, dirty: &[PixelRect]);

    fn fill_rect(&mut self, r: PixelRect, c: Rgba);
    fn draw_rect(&mut self, r: PixelRect, c: Rgba, width: i32);
    fn draw_line(&mut self, a: PixelPos, b: PixelPos, c: Rgba, kind: LineKind);

    /// Text drawing that assumes a monospace grid. origin is the top-left of the row.
    fn draw_run(&mut self, origin: PixelPos, run: &GlyphRun<'_>, style: &TextStyle);

    fn push_clip(&mut self, r: PixelRect);
    fn pop_clip(&mut self);
}

/// A recorded glyph run (owned version).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedRun {
    pub text: Box<str>,
    pub advances: Box<[i32]>,
}

impl RecordedRun {
    fn of(run: &GlyphRun<'_>) -> RecordedRun {
        RecordedRun {
            text: run.text.into(),
            advances: run.advances.into(),
        }
    }
}

/// A recorded draw command (spec §11.1).
#[derive(Clone, Debug, PartialEq)]
pub enum DrawCommand {
    Begin,
    End {
        dirty: Vec<PixelRect>,
    },
    FillRect {
        r: PixelRect,
        c: Rgba,
    },
    DrawRect {
        r: PixelRect,
        c: Rgba,
        width: i32,
    },
    DrawLine {
        a: PixelPos,
        b: PixelPos,
        c: Rgba,
        kind: LineKind,
    },
    DrawRun {
        origin: PixelPos,
        run: RecordedRun,
        style: TextStyle,
    },
    PushClip(PixelRect),
    PopClip,
}

/// Records every `RenderTarget` call as a list of structs (spec §11.1).
///
/// Comparing the draw command list with the expected value verifies that drawing is
/// identical without any GPU or screen. Regression detection relies entirely on this.
#[derive(Default)]
pub struct RecordingTarget {
    commands: Vec<DrawCommand>,
}

impl RecordingTarget {
    #[must_use]
    pub fn new() -> RecordingTarget {
        RecordingTarget::default()
    }

    #[must_use]
    pub fn commands(&self) -> &[DrawCommand] {
        &self.commands
    }

    /// Concatenates the text of all recorded glyph runs (for verifying the body text).
    #[must_use]
    pub fn drawn_text(&self) -> String {
        self.commands
            .iter()
            .filter_map(|c| match c {
                DrawCommand::DrawRun { run, .. } => Some(&*run.text),
                _ => None,
            })
            .collect()
    }

    /// The dirty rects of the recorded `End` (the last one).
    #[must_use]
    pub fn last_dirty(&self) -> Option<&[PixelRect]> {
        self.commands.iter().rev().find_map(|c| match c {
            DrawCommand::End { dirty } => Some(dirty.as_slice()),
            _ => None,
        })
    }

    pub fn clear(&mut self) {
        self.commands.clear();
    }

    /// Formats the draw command list into stable text (spec §11.1).
    ///
    /// # Why text
    ///
    /// The "take a screenshot and compare images" approach fails whenever pixels move
    /// slightly due to differences in antialiasing implementations or font versions.
    /// And when it fails, all you learn is that "something differs"; the cause has to
    /// be found by eye.
    ///
    /// This engine assumes an integer grid (P3) and every draw instruction uses integer
    /// coordinates, so we can **compare the instruction list itself**. A difference reads
    /// like "the x of `draw_run` went from 40 to 48", so the cause is visible directly
    /// in the diff. It needs neither a GPU nor fonts, so it runs on
    /// Linux CI.
    ///
    /// The format is one command per line. Columns are space-separated, and the meaning
    /// of a line is determined by the instruction name at its start.
    #[must_use]
    #[expect(clippy::excessive_nesting, reason = "legacy")]
    pub fn to_golden_text(&self) -> String {
        let mut out = String::new();
        for cmd in &self.commands {
            match cmd {
                DrawCommand::Begin => out.push_str("begin\n"),
                DrawCommand::End { dirty } => {
                    out.push_str("end            dirty=[");
                    for (i, r) in dirty.iter().enumerate() {
                        if i > 0 {
                            out.push_str("; ");
                        }
                        out.push_str(&fmt_rect(*r));
                    }
                    out.push_str("]\n");
                }
                DrawCommand::FillRect { r, c } => {
                    out.push_str(&format!(
                        "fill_rect      {} c={}\n",
                        fmt_rect(*r),
                        fmt_rgba(*c)
                    ));
                }
                DrawCommand::DrawRect { r, c, width } => {
                    out.push_str(&format!(
                        "draw_rect      {} c={} width={width}\n",
                        fmt_rect(*r),
                        fmt_rgba(*c)
                    ));
                }
                DrawCommand::DrawLine { a, b, c, kind } => {
                    out.push_str(&format!(
                        "draw_line      a=({},{}) b=({},{}) c={} kind={}\n",
                        a.x,
                        a.y,
                        b.x,
                        b.y,
                        fmt_rgba(*c),
                        fmt_line_kind(*kind)
                    ));
                }
                DrawCommand::DrawRun { origin, run, style } => {
                    out.push_str(&format!(
                        "draw_run       at=({},{}) adv={:?} {} text={}\n",
                        origin.x,
                        origin.y,
                        run.advances,
                        fmt_style(style),
                        escape_text(&run.text)
                    ));
                }
                DrawCommand::PushClip(r) => {
                    out.push_str(&format!("push_clip      {}\n", fmt_rect(*r)));
                }
                DrawCommand::PopClip => out.push_str("pop_clip\n"),
            }
        }
        out
    }
}

fn fmt_rect(r: PixelRect) -> String {
    format!("x={} y={} w={} h={}", r.x, r.y, r.w, r.h)
}

fn fmt_rgba(c: Rgba) -> String {
    format!("#{:02X}{:02X}{:02X}{:02X}", c.r, c.g, c.b, c.a)
}

fn fmt_line_kind(k: LineKind) -> &'static str {
    match k {
        LineKind::Solid => "solid",
        LineKind::Dash => "dash",
        LineKind::Wave => "wave",
    }
}

fn fmt_style(s: &TextStyle) -> String {
    use crate::style::{FontWeight, TextDecoration};
    let fg = s.fg.map_or_else(|| "-".to_owned(), fmt_rgba);
    let bg = s.bg.map_or_else(|| "-".to_owned(), fmt_rgba);
    let weight = match s.weight {
        FontWeight::Normal => "normal",
        FontWeight::Bold => "bold",
    };
    let deco = match s.decoration {
        TextDecoration::None => "none",
        TextDecoration::Underline => "underline",
        TextDecoration::Wave => "wave",
        TextDecoration::Strike => "strike",
        TextDecoration::DoubleUnderline => "double_underline",
        TextDecoration::DottedUnderline => "dotted_underline",
    };
    format!(
        "fg={fg} bg={bg} weight={weight} italic={} deco={deco}",
        s.italic
    )
}

/// Makes line breaks and tabs visible so the golden text keeps one command per line.
fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

impl RenderTarget for RecordingTarget {
    fn begin(&mut self) {
        self.commands.push(DrawCommand::Begin);
    }

    fn end(&mut self, dirty: &[PixelRect]) {
        self.commands.push(DrawCommand::End {
            dirty: dirty.to_vec(),
        });
    }

    fn fill_rect(&mut self, r: PixelRect, c: Rgba) {
        self.commands.push(DrawCommand::FillRect { r, c });
    }

    fn draw_rect(&mut self, r: PixelRect, c: Rgba, width: i32) {
        self.commands.push(DrawCommand::DrawRect { r, c, width });
    }

    fn draw_line(&mut self, a: PixelPos, b: PixelPos, c: Rgba, kind: LineKind) {
        self.commands.push(DrawCommand::DrawLine { a, b, c, kind });
    }

    fn draw_run(&mut self, origin: PixelPos, run: &GlyphRun<'_>, style: &TextStyle) {
        self.commands.push(DrawCommand::DrawRun {
            origin,
            run: RecordedRun::of(run),
            style: *style,
        });
    }

    fn push_clip(&mut self, r: PixelRect) {
        self.commands.push(DrawCommand::PushClip(r));
    }

    fn pop_clip(&mut self) {
        self.commands.push(DrawCommand::PopClip);
    }
}
