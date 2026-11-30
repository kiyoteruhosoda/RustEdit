//! The three `Decoration` kinds and the `DecorationSource` mechanism (spec §6.3 / §6.4).
//!
//! There are only three kinds of decoration, and **no more will be added**. Every new
//! feature must be expressed as a combination of these three. Adding a feature means
//! only "implement a `DecorationSource` and register it", and requires no change at
//! all to `Renderer`.
use std::ops::Range;

use edicore_layout::{Column, LayoutRow, LayoutSnapshot};

use crate::style::{LineStyle, OverlayKind, SpanShape, TextStyle};

/// Number of draw layers (spec §6.2). Fixed at six layers, 0..=5 (E-18).
pub const LAYER_COUNT: usize = 6;

/// Layer number (spec §6.2).
pub mod layer {
    /// Background (built into the engine)
    pub const BACKGROUND: u8 = 0;
    /// Whole-line background
    pub const LINE_BACKGROUND: u8 = 1;
    /// Selection and search-hit background
    pub const SELECTION: u8 = 2;
    /// Body glyphs (this is the only layer that draws glyphs)
    pub const TEXT: u8 = 3;
    /// Underlines, wavy lines, column guides, control-character symbols
    pub const UNDERLAY: u8 = 4;
    /// Caret, IME, matching brackets
    pub const OVERLAY: u8 = 5;
}

/// Decoration (spec §6.3).
#[derive(Clone, Debug, PartialEq)]
pub enum Decoration {
    /// Decoration over a column range. Never spans rows (split into several if it would)
    Span {
        row: LayoutRow,
        cols: Range<Column>,
        style: TextStyle,
        /// How to draw it (spec §6.2 / E-19). Defaults to `Fill`
        shape: SpanShape,
    },
    /// Decoration over a whole line
    Line { row: LayoutRow, style: LineStyle },
    /// Decoration at one specific point
    Overlay {
        row: LayoutRow,
        col: Column,
        kind: OverlayKind,
    },
}

impl Decoration {
    /// A `Span` that fills a column range / applies text decoration (default shape).
    #[must_use]
    pub fn span(row: LayoutRow, cols: Range<Column>, style: TextStyle) -> Decoration {
        Decoration::Span {
            row,
            cols,
            style,
            shape: SpanShape::Fill,
        }
    }

    /// A `Span` with an explicit shape.
    #[must_use]
    pub fn shaped_span(
        row: LayoutRow,
        cols: Range<Column>,
        style: TextStyle,
        shape: SpanShape,
    ) -> Decoration {
        Decoration::Span {
            row,
            cols,
            style,
            shape,
        }
    }

    #[must_use]
    pub fn row(&self) -> LayoutRow {
        match self {
            Decoration::Span { row, .. }
            | Decoration::Line { row, .. }
            | Decoration::Overlay { row, .. } => *row,
        }
    }
}

/// A source of decorations (spec §6.4).
///
/// Implementations hold results pushed from workers such as syntax analysis, search and
/// diff display, and `collect` emits decorations for **visible rows only**. Returning
/// decorations for the whole document is forbidden (spec §6.6). A source that holds the
/// whole document must binary-search internally to cut out the visible range.
pub trait DecorationSource: Send {
    /// Draw layer number (0..=5) (spec §6.2)
    fn layer(&self) -> u8;

    /// Pushes the decorations for the displayed range into out.
    /// Implementations should avoid allocation and reuse out.
    fn collect(&self, snap: &LayoutSnapshot, rows: Range<LayoutRow>, out: &mut Vec<Decoration>);

    /// The version at which this source last changed. Used to decide on partial redraws
    fn version(&self) -> u64;
}
