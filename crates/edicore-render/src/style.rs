//! Decoration styles (spec §6.3).

use crate::geometry::{LineKind, Rgba};

/// Font weight.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default)]
pub enum FontWeight {
    #[default]
    Normal,
    Bold,
}

/// Text decoration line.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, Default)]
pub enum TextDecoration {
    #[default]
    None,
    Underline,
    Wave,
    Strike,
    /// Double underline for IME clauses (spec §8.2)
    DoubleUnderline,
    /// Dotted underline for unconverted IME clauses (spec §8.2)
    DottedUnderline,
}

/// Style for column-range decorations (spec §6.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct TextStyle {
    pub fg: Option<Rgba>,
    pub bg: Option<Rgba>,
    pub weight: FontWeight,
    pub italic: bool,
    pub decoration: TextDecoration,
}

/// How a column-range decoration is drawn (spec §6.2 layer 4 / E-19).
///
/// Previously the renderer chose how to draw based on **implicit geometric
/// conventions** such as "a zero-width Span is a vertical line" and "a Span with only
/// `bg` is a dashed rectangle". That approach could not tell legitimate zero-width
/// markers (such as a zero-length selection) from column guide lines, and the
/// conventions implicitly grew every time a style combination was added.
///
/// So the drawing method is held as an explicit kind, and the renderer does no shape
/// detection at all. The **meaning** of a decoration is still outside the renderer's
/// concern (P4); all this expresses is "line, box or fill".
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SpanShape {
    /// Fills a column range / applies text decoration (default).
    #[default]
    Fill,
    /// Draws a vertical line at the left edge of the range (column guide; spec §9.9).
    /// The column width is ignored.
    VerticalRule,
    /// Dashed outline.
    DashedOutline,
    /// Control-character visualization symbol (spec §9.8). Drawn only with line
    /// segments and rectangles.
    Symbol(ControlSymbol),
}

/// Control-character visualization symbols (spec §9.8).
///
/// To remove the font dependency, they are drawn with **line segments and
/// rectangles** rather than glyphs.
/// The symbol's column range is given by `cols` of `Decoration::Span`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum ControlSymbol {
    /// TAB: right arrow that stretches with the column width
    Tab,
    /// LF-only line break: down arrow (`↓`)
    LineFeed,
    /// CR-only line break: left-pointing return arrow (`←`)
    CarriageReturn,
    /// CRLF: return arrow (`↵`)
    CrLf,
    /// Other Unicode line breaks (VT/FF/NEL/LS/PS)
    OtherBreak,
    /// End of file (`[EOF]`)
    Eof,
    /// Half-width space: middle dot
    HalfSpace,
    /// Full-width space: dashed box + middle dot
    FullSpace,
}

/// Style for whole-line decorations (spec §6.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct LineStyle {
    pub bg: Option<Rgba>,
    /// Active-line underline (spec §9.5)
    pub underline: Option<(Rgba, LineKind)>,
}

/// Kind of IME clause (spec §8.2).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum ImeClauseKind {
    /// Being input (unconverted)
    Input,
    /// Converted
    Converted,
    /// Conversion target (focused clause)
    TargetConverted,
    /// Conversion target (unconverted)
    TargetNotConverted,
}

impl ImeClauseKind {
    /// The underline kind used for the clause (spec §8.2).
    #[must_use]
    pub fn decoration(self) -> TextDecoration {
        match self {
            ImeClauseKind::Input | ImeClauseKind::TargetNotConverted => {
                TextDecoration::DottedUnderline
            }
            ImeClauseKind::Converted => TextDecoration::Underline,
            ImeClauseKind::TargetConverted => TextDecoration::DoubleUnderline,
        }
    }

    /// Whether this is the focused clause (inverts the background).
    #[must_use]
    pub fn is_target(self) -> bool {
        matches!(
            self,
            ImeClauseKind::TargetConverted | ImeClauseKind::TargetNotConverted
        )
    }
}

/// Kind of single-point decoration (spec §6.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum OverlayKind {
    Caret { primary: bool, overwrite: bool },
    ImeComposition { kind: ImeClauseKind },
    MatchingBracket,
    DropMarker,
}
