//! Background of diff lines (layer 1; spec §9.2 / E-10).
//!
//! The change marks themselves are drawn in the Gutter ([`crate::marks::GutterMarks`]),
//! but a faint background can also be laid on the body side. Computing the diff is not
//! this crate's responsibility; the caller (comparing with the saved content) pushes
//! the result.

use std::ops::Range;

use edicore_layout::{LayoutRow, LayoutSnapshot, LogicalLine};

use super::VersionedState;
use crate::decoration::{Decoration, DecorationSource};
use crate::geometry::Rgba;
use crate::marks::ChangeKind;
use crate::style::LineStyle;

/// One logical line that has changed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DiffLine {
    pub line: LogicalLine,
    pub kind: ChangeKind,
}

/// Background of diff lines.
pub struct DiffLineSource {
    /// Sorted by ascending logical line
    lines: VersionedState<Vec<DiffLine>>,
    unsaved: Rgba,
    saved: Rgba,
}

impl DiffLineSource {
    #[must_use]
    pub fn new(unsaved: Rgba, saved: Rgba) -> DiffLineSource {
        DiffLineSource {
            lines: VersionedState::new(Vec::new()),
            unsaved,
            saved,
        }
    }

    /// Replaces the diff lines. The input may be in any order.
    pub fn set_lines(&self, mut lines: Vec<DiffLine>) {
        lines.sort_by_key(|d| d.line);
        lines.dedup_by_key(|d| d.line);
        self.lines.set(lines);
    }

    pub fn clear(&self) {
        self.lines.update(|v| {
            if v.is_empty() {
                return false;
            }
            v.clear();
            true
        });
    }

    fn color(&self, kind: ChangeKind) -> Rgba {
        match kind {
            ChangeKind::Unsaved => self.unsaved,
            ChangeKind::Saved => self.saved,
        }
    }
}

impl DecorationSource for DiffLineSource {
    fn layer(&self) -> u8 {
        crate::decoration::layer::LINE_BACKGROUND
    }

    fn collect(&self, snap: &LayoutSnapshot, rows: Range<LayoutRow>, out: &mut Vec<Decoration>) {
        self.lines.with(|lines| {
            if lines.is_empty() {
                return;
            }
            for row_no in rows.start.0..rows.end.0 {
                let Some(row) = snap.row(LayoutRow(row_no)) else {
                    continue;
                };
                // A source holding everything cuts out the visible range by binary search
                // (spec §6.6)
                let Ok(idx) = lines.binary_search_by_key(&row.source, |d| d.line) else {
                    continue;
                };
                out.push(Decoration::Line {
                    row: LayoutRow(row_no),
                    style: LineStyle {
                        bg: Some(self.color(lines[idx].kind)),
                        underline: None,
                    },
                });
            }
        });
    }

    fn version(&self) -> u64 {
        self.lines.version()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use edicore_layout::{Document, FontMetrics, LayoutConfig, LayoutEngine};

    #[test]
    fn emits_background_for_changed_lines_only() {
        let doc = Document::from_text("a\nb\nc\nd\n");
        let snap =
            LayoutEngine::new(LayoutConfig::default(), FontMetrics::headless()).rebuild_all(&doc);
        let src = DiffLineSource::new(Rgba::rgb(250, 230, 200), Rgba::rgb(200, 250, 200));
        src.set_lines(vec![
            DiffLine {
                line: LogicalLine(2),
                kind: ChangeKind::Saved,
            },
            DiffLine {
                line: LogicalLine(0),
                kind: ChangeKind::Unsaved,
            },
        ]);
        let mut out = Vec::new();
        src.collect(&snap, LayoutRow(0)..LayoutRow(snap.row_count()), &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].row(), LayoutRow(0));
        assert_eq!(out[1].row(), LayoutRow(2));
        let Decoration::Line { style, .. } = &out[0] else {
            panic!("Line");
        };
        assert_eq!(style.bg, Some(Rgba::rgb(250, 230, 200)));
    }

    #[test]
    fn clear_bumps_version_only_when_needed() {
        let src = DiffLineSource::new(Rgba::rgb(1, 1, 1), Rgba::rgb(2, 2, 2));
        let v0 = src.version();
        src.clear();
        assert_eq!(src.version(), v0, "empty → empty is no change");
        src.set_lines(vec![DiffLine {
            line: LogicalLine(1),
            kind: ChangeKind::Unsaved,
        }]);
        assert!(src.version() > v0);
    }
}
