//! Column guide lines (layer 4; spec §9.9).
//!
//! Draws a vertical line at the given column (default 80). Emitted as
//! `SpanShape::VerticalRule`; the renderer does not guess the shape and draws it as a
//! vertical line as-is (E-19).

use std::ops::Range;

use edicore_layout::{Column, LayoutRow, LayoutSnapshot};

use super::VersionedState;
use crate::decoration::{layer, Decoration, DecorationSource};
use crate::geometry::Rgba;
use crate::style::{SpanShape, TextStyle};

/// Column guide.
pub struct ColumnGuideSource {
    guide_col: VersionedState<Option<Column>>,
    color: Rgba,
}

impl ColumnGuideSource {
    #[must_use]
    pub fn new(color: Rgba, guide_col: Option<Column>) -> ColumnGuideSource {
        ColumnGuideSource {
            guide_col: VersionedState::new(guide_col),
            color,
        }
    }

    pub fn set_guide_col(&self, col: Option<Column>) {
        self.guide_col.set_if_changed(col);
    }
}

impl DecorationSource for ColumnGuideSource {
    fn layer(&self) -> u8 {
        layer::UNDERLAY
    }

    fn collect(&self, snap: &LayoutSnapshot, rows: Range<LayoutRow>, out: &mut Vec<Decoration>) {
        let Some(Some(col)) = self.guide_col.get() else {
            return;
        };
        let end = rows.end.0.min(snap.row_count());
        for row in rows.start.0..end {
            out.push(Decoration::shaped_span(
                LayoutRow(row),
                col..col,
                TextStyle {
                    fg: Some(self.color),
                    ..TextStyle::default()
                },
                SpanShape::VerticalRule,
            ));
        }
    }

    fn version(&self) -> u64 {
        self.guide_col.version()
    }
}
