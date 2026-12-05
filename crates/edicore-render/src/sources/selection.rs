//! Selection (spec §9.7). Normal selection and rectangular selection.

use std::ops::Range;

use edicore_layout::{Column, LayoutPos, LayoutRow, LayoutSnapshot};
use edicore_text::LogicalPos;

use super::VersionedState;
use crate::decoration::{layer, Decoration, DecorationSource};
use crate::geometry::Rgba;
use crate::style::TextStyle;

/// Selection state.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Selection {
    /// Normal selection (held as logical positions). Pass it normalized to start <= end.
    Normal { start: LogicalPos, end: LogicalPos },
    /// Rectangular selection (held as layout positions; spec §9.7)
    Rect { anchor: LayoutPos, head: LayoutPos },
}

/// Normal and rectangular selection (layer 2).
pub struct SelectionSource {
    state: VersionedState<Option<Selection>>,
    color: Rgba,
}

impl SelectionSource {
    #[must_use]
    pub fn new(color: Rgba) -> SelectionSource {
        SelectionSource {
            state: VersionedState::new(None),
            color,
        }
    }

    pub fn set_selection(&self, sel: Option<Selection>) {
        self.state.set_if_changed(sel);
    }

    /// Current selection state.
    #[must_use]
    pub fn selection(&self) -> Option<Selection> {
        self.state.get().flatten()
    }

    fn style(&self) -> TextStyle {
        TextStyle {
            bg: Some(self.color),
            ..TextStyle::default()
        }
    }
}

impl DecorationSource for SelectionSource {
    fn layer(&self) -> u8 {
        layer::SELECTION
    }

    fn collect(&self, snap: &LayoutSnapshot, rows: Range<LayoutRow>, out: &mut Vec<Decoration>) {
        let Some(Some(sel)) = self.state.get() else {
            return;
        };
        match sel {
            Selection::Normal { start, end } => {
                collect_normal(snap, rows, start, end, self.style(), out);
            }
            Selection::Rect { anchor, head } => {
                let row0 = anchor.row.0.min(head.row.0).max(rows.start.0);
                let row1 = (anchor.row.0.max(head.row.0) + 1).min(rows.end.0);
                let c0 = Column(anchor.col.0.min(head.col.0));
                let c1 = Column(anchor.col.0.max(head.col.0));
                // Fill min_col..max_col on each row, even if the row has fewer columns
                for row in row0..row1 {
                    out.push(Decoration::span(LayoutRow(row), c0..c1, self.style()));
                }
            }
        }
    }

    fn version(&self) -> u64 {
        self.state.version()
    }
}

#[expect(clippy::too_many_arguments, reason = "legacy")]
fn collect_normal(
    snap: &LayoutSnapshot,
    rows: Range<LayoutRow>,
    start: LogicalPos,
    end: LogicalPos,
    style: TextStyle,
    out: &mut Vec<Decoration>,
) {
    for row_no in rows.start.0..rows.end.0 {
        let Some(row) = snap.row(LayoutRow(row_no)) else {
            continue;
        };
        let line = row.source;
        if line < start.line || line > end.line {
            continue;
        }
        let row_start = row.start_byte.0;
        let row_end = row_start + u32::try_from(row.text.len()).unwrap_or(0);

        let sel_start = if line == start.line { start.byte.0 } else { 0 };
        let sel_end = if line == end.line {
            end.byte.0
        } else {
            u32::MAX
        };

        if sel_end <= row_start || sel_start > row_end {
            continue;
        }

        let b0 = sel_start.max(row_start) - row_start;
        let c0 = row.col_at(b0 as usize);
        let (c1, extend_newline) = if sel_end >= row_end {
            // Selected to end of row. If it continues to the next logical line, fill the end
            // of the last wrapped row including one column for the newline (spec §9.7)
            let is_last_wrap_row = row_no + 1 >= snap.row_count()
                || snap
                    .row(LayoutRow(row_no + 1))
                    .map_or(true, |next| next.source != line);
            let continues = line < end.line;
            (Column(row.width_cols), is_last_wrap_row && continues)
        } else {
            (row.col_at((sel_end - row_start) as usize), false)
        };

        let c1 = if extend_newline { Column(c1.0 + 1) } else { c1 };
        if c0 < c1 {
            out.push(Decoration::span(LayoutRow(row_no), c0..c1, style));
        }
    }
}
