//! Active-line background and underline (spec §6.4 / §9.5).

use std::ops::Range;

use edicore_layout::{LayoutRow, LayoutSnapshot};
use edicore_text::LogicalLine;

use super::VersionedState;
use crate::decoration::{layer, Decoration, DecorationSource};
use crate::geometry::{LineKind, Rgba};
use crate::style::LineStyle;

/// Active-line background (layer 1).
pub struct ActiveLineSource {
    state: VersionedState<Option<LogicalLine>>,
    color: Rgba,
}

impl ActiveLineSource {
    #[must_use]
    pub fn new(color: Rgba) -> ActiveLineSource {
        ActiveLineSource {
            state: VersionedState::new(None),
            color,
        }
    }

    pub fn set_active_line(&self, line: Option<LogicalLine>) {
        self.state.set_if_changed(line);
    }
}

impl DecorationSource for ActiveLineSource {
    fn layer(&self) -> u8 {
        layer::LINE_BACKGROUND
    }

    fn collect(&self, snap: &LayoutSnapshot, rows: Range<LayoutRow>, out: &mut Vec<Decoration>) {
        let Some(Some(line)) = self.state.get() else {
            return;
        };
        // Lay the background on every layout row that belongs to the logical line
        let line_rows = snap.rows_of_line(line);
        let start = line_rows.start.0.max(rows.start.0);
        let end = line_rows.end.0.min(rows.end.0);
        for row in start..end {
            out.push(Decoration::Line {
                row: LayoutRow(row),
                style: LineStyle {
                    bg: Some(self.color),
                    underline: None,
                },
            });
        }
    }

    fn version(&self) -> u64 {
        self.state.version()
    }
}

/// Active-line underline (layer 4; spec §9.5).
///
/// By default it is drawn only on the layout row containing the caret. While there is a
/// selection, the caller sets it to `set_row(None)` (configurable).
pub struct ActiveLineUnderlineSource {
    state: VersionedState<Option<LayoutRow>>,
    color: Rgba,
    kind: LineKind,
}

impl ActiveLineUnderlineSource {
    #[must_use]
    pub fn new(color: Rgba, kind: LineKind) -> ActiveLineUnderlineSource {
        ActiveLineUnderlineSource {
            state: VersionedState::new(None),
            color,
            kind,
        }
    }

    pub fn set_row(&self, row: Option<LayoutRow>) {
        self.state.set_if_changed(row);
    }
}

impl DecorationSource for ActiveLineUnderlineSource {
    fn layer(&self) -> u8 {
        layer::UNDERLAY
    }

    fn collect(&self, _snap: &LayoutSnapshot, rows: Range<LayoutRow>, out: &mut Vec<Decoration>) {
        let Some(Some(row)) = self.state.get() else {
            return;
        };
        if row >= rows.start && row < rows.end {
            out.push(Decoration::Line {
                row,
                style: LineStyle {
                    bg: None,
                    underline: Some((self.color, self.kind)),
                },
            });
        }
    }

    fn version(&self) -> u64 {
        self.state.version()
    }
}
