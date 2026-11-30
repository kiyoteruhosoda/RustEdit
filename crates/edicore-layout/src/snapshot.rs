//! `LayoutSnapshot` — the only data the Render layer refers to (spec §5.1).

use std::ops::Range;
use std::sync::Arc;

use edicore_text::{ByteOffset, LogicalLine, LogicalPos};

use crate::row::{LineLayout, RowRef};
use crate::store::LineStore;
use crate::{Column, FontMetrics, LayoutConfig, LayoutPos, LayoutRow};

/// Which side the caret belongs to (spec §3.3).
///
/// The end of a wrapped row and the start of the next row point to the same logical
/// position, so the logical ↔ layout round trip is not idempotent. `to_layout` defaults to
/// the "line start side (Downstream)", and the caret keeps its affinity separately.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Affinity {
    /// At a wrap boundary, attaches to the end of the previous display row
    Upstream,
    /// At a wrap boundary, attaches to the start of the next display row (default)
    #[default]
    Downstream,
}

/// Immutable layout snapshot. Shared via `Arc` (spec §5.1).
///
/// The render thread reads only this and never refers to `Document` (P2).
///
/// Internally a sequence of `Arc<LineLayout>` **per logical line**. Lines an edit did not
/// change share their data across snapshots, so the creation cost is only pointer copies
/// proportional to the line count, with no copying of line contents (E-11).
pub struct LayoutSnapshot {
    store: Arc<LineStore>,
    doc_version: u64,
    layout_version: u64,
    metrics: FontMetrics,
    config: LayoutConfig,
}

impl LayoutSnapshot {
    pub(crate) fn new(
        store: Arc<LineStore>,
        doc_version: u64,
        layout_version: u64,
        metrics: FontMetrics,
        config: LayoutConfig,
    ) -> LayoutSnapshot {
        store.debug_validate();
        LayoutSnapshot {
            store,
            doc_version,
            layout_version,
            metrics,
            config,
        }
    }

    /// Iterates over all display rows from the start.
    pub fn iter_rows(&self) -> impl Iterator<Item = RowRef<'_>> + '_ {
        self.store.iter_lines().enumerate().flat_map(|(i, line)| {
            let source = LogicalLine(u32::try_from(i).unwrap_or(u32::MAX));
            line.rows().iter().map(move |r| RowRef::new(source, r))
        })
    }

    /// Iterates over the display rows in the given range (for rendering the visible range).
    pub fn iter_rows_in(&self, rows: Range<LayoutRow>) -> impl Iterator<Item = RowRef<'_>> + '_ {
        let end = rows.end.0.min(self.row_count());
        (rows.start.0..end).filter_map(move |r| self.row(LayoutRow(r)))
    }

    #[must_use]
    pub fn row_count(&self) -> u32 {
        self.store.row_count()
    }

    #[must_use]
    pub fn line_count(&self) -> u32 {
        self.store.line_count()
    }

    /// Layout of a logical line. `None` if out of range.
    #[must_use]
    pub fn line(&self, line: LogicalLine) -> Option<&LineLayout> {
        self.store.line(line.0).map(Arc::as_ref)
    }

    /// Out-of-range values are clamped to the last row. `None` only for an empty snapshot.
    #[must_use]
    pub fn row(&self, row: LayoutRow) -> Option<RowRef<'_>> {
        let count = self.row_count();
        if count == 0 {
            return None;
        }
        let row = row.0.min(count - 1);
        let (line_idx, wrap) = self.store.locate_row(row)?;
        let line = self.store.line(line_idx)?;
        let layout = line.rows().get(wrap as usize)?;
        Some(RowRef::new(LogicalLine(line_idx), layout))
    }

    #[must_use]
    pub fn doc_version(&self) -> u64 {
        self.doc_version
    }

    #[must_use]
    pub fn layout_version(&self) -> u64 {
        self.layout_version
    }

    #[must_use]
    pub fn metrics(&self) -> FontMetrics {
        self.metrics
    }

    #[must_use]
    pub fn config(&self) -> &LayoutConfig {
        &self.config
    }

    /// Display row range for a logical line. O(1) (direct index lookup).
    #[must_use]
    pub fn rows_of_line(&self, line: LogicalLine) -> Range<LayoutRow> {
        let count = self.line_count();
        if line.0 >= count {
            let end = self.row_count();
            return LayoutRow(end)..LayoutRow(end);
        }
        LayoutRow(self.store.row_start_of_line(line.0))
            ..LayoutRow(self.store.row_start_of_line(line.0 + 1))
    }

    /// Logical → layout conversion. Returns the "line start side" at wrap boundaries
    /// (spec §3.3).
    #[must_use]
    pub fn to_layout(&self, pos: LogicalPos) -> LayoutPos {
        self.to_layout_with_affinity(pos, Affinity::Downstream)
    }

    /// Whether the logical line is hidden by a fold (E-22).
    #[must_use]
    pub fn is_line_hidden(&self, line: LogicalLine) -> bool {
        self.line(line).map(|l| l.is_hidden()).unwrap_or(false)
    }

    /// Rendered byte length of the logical line. The cutoff position for a cut-off line (E-21).
    /// 0 for out-of-range lines.
    #[must_use]
    pub fn line_visible_len(&self, line: LogicalLine) -> u32 {
        self.line(line).map(|l| l.visible_len()).unwrap_or(0)
    }

    /// Whether the logical line hit the rendering cutoff (E-21).
    #[must_use]
    pub fn line_truncated_at(&self, line: LogicalLine) -> Option<u32> {
        self.line(line).and_then(|l| l.truncated_at())
    }

    /// Rounds a logical position to a "displayable position" (E-21 / E-22).
    ///
    /// - On a cut-off line, the position cannot go past the cutoff.
    /// - A line hidden by a fold snaps to the end of the previous visible line (or to the
    ///   start of the next visible line if there is none before). A caret left inside a fold
    ///   cannot be drawn anywhere on screen and the arrow keys would stop working.
    ///
    /// Code that moves the caret passes the position through this before committing it.
    #[must_use]
    pub fn clamp_logical(&self, pos: LogicalPos) -> LogicalPos {
        let count = self.line_count();
        if count == 0 {
            return LogicalPos {
                line: LogicalLine(0),
                byte: ByteOffset(0),
            };
        }
        let mut line = LogicalLine(pos.line.0.min(count - 1));

        if self.is_line_hidden(line) {
            match self.nearest_visible_line(line) {
                Some(visible) if visible.0 < line.0 => {
                    // Landed above: sit at that line's end.
                    line = visible;
                    return LogicalPos {
                        line,
                        byte: ByteOffset(self.line_visible_len(line)),
                    };
                }
                Some(visible) => {
                    return LogicalPos {
                        line: visible,
                        byte: ByteOffset(0),
                    };
                }
                None => {}
            }
        }

        let limit = self.line_visible_len(line);
        LogicalPos {
            line,
            byte: ByteOffset(pos.byte.0.min(limit)),
        }
    }

    /// The nearest visible line from a hidden line. Prefers earlier lines, otherwise later ones.
    fn nearest_visible_line(&self, from: LogicalLine) -> Option<LogicalLine> {
        for l in (0..from.0).rev() {
            if !self.is_line_hidden(LogicalLine(l)) {
                return Some(LogicalLine(l));
            }
        }
        for l in (from.0 + 1)..self.line_count() {
            if !self.is_line_hidden(LogicalLine(l)) {
                return Some(LogicalLine(l));
            }
        }
        None
    }

    /// Logical → layout conversion (with affinity).
    #[must_use]
    pub fn to_layout_with_affinity(&self, pos: LogicalPos, affinity: Affinity) -> LayoutPos {
        // E-21 / E-22: a position past the cutoff, or on a line hidden by a fold, has no
        // corresponding display row at all. Snap it to a visible position first.
        let pos = self.clamp_logical(pos);
        let Some(line) = self.line(pos.line) else {
            // The logical line does not exist → clamp to the end
            let last = self.row_count().saturating_sub(1);
            let col = self.row(LayoutRow(last)).map_or(0, |r| r.width_cols);
            return LayoutPos {
                row: LayoutRow(last),
                col: Column(col),
            };
        };
        let rows = line.rows();
        if rows.is_empty() {
            // Every line was folded away — nothing to point at.
            return LayoutPos {
                row: LayoutRow(0),
                col: Column(0),
            };
        }
        // Find the display row containing pos.byte. On an exact boundary, affinity decides.
        let mut idx = rows
            .partition_point(|r| match affinity {
                Affinity::Downstream => r.start_byte <= pos.byte,
                Affinity::Upstream => r.start_byte < pos.byte,
            })
            .saturating_sub(1);
        // Clamp when Upstream lands before the first row
        idx = idx.min(rows.len().saturating_sub(1));
        let Some(row) = rows.get(idx) else {
            return LayoutPos {
                row: LayoutRow(0),
                col: Column(0),
            };
        };
        let byte_in_row = (pos.byte.0.saturating_sub(row.start_byte.0)) as usize;
        let byte_in_row = clamp_to_char_boundary(&row.text, byte_in_row);
        LayoutPos {
            row: LayoutRow(
                self.store.row_start_of_line(pos.line.0) + u32::try_from(idx).unwrap_or(0),
            ),
            col: row.col_at(byte_in_row),
        }
    }

    /// Layout → logical conversion. Clamps to the end of the line (spec §3.3).
    #[must_use]
    pub fn to_logical(&self, pos: LayoutPos) -> LogicalPos {
        let Some(row) = self.row(pos.row) else {
            return LogicalPos {
                line: LogicalLine(0),
                byte: ByteOffset(0),
            };
        };
        let byte_in_row = row.byte_of_col(pos.col);
        LogicalPos {
            line: row.source,
            byte: ByteOffset(row.start_byte.0 + u32::try_from(byte_in_row).unwrap_or(0)),
        }
    }
}

fn clamp_to_char_boundary(text: &str, mut byte: usize) -> usize {
    byte = byte.min(text.len());
    while byte > 0 && !text.is_char_boundary(byte) {
        byte -= 1;
    }
    byte
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LayoutConfig, LayoutEngine, WrapMode};
    use edicore_text::{CharIndex, Document};

    fn engine(wrap: WrapMode) -> LayoutEngine {
        let config = LayoutConfig {
            wrap,
            ..LayoutConfig::default()
        };
        LayoutEngine::new(config, FontMetrics::headless())
    }

    /// Checks that the display row sequences of two snapshots match exactly.
    fn assert_rows_eq(a: &LayoutSnapshot, b: &LayoutSnapshot) {
        let ra: Vec<_> = a.iter_rows().collect();
        let rb: Vec<_> = b.iter_rows().collect();
        assert_eq!(ra, rb);
        assert_eq!(a.row_count(), b.row_count());
        assert_eq!(a.line_count(), b.line_count());
    }

    #[test]
    fn nowrap_roundtrip_is_idempotent() {
        let doc = Document::from_text("hello\n日本語\ttext\nlast");
        let snap = engine(WrapMode::NoWrap).rebuild_all(&doc);
        // ∀ pos: to_logical(to_layout(pos)) == pos (with NoWrap, on char boundaries)
        for line_no in 0..doc.line_count() {
            let line = LogicalLine(line_no);
            let text: String = doc.line(line).into();
            for (b, _) in text.char_indices() {
                let pos = LogicalPos {
                    line,
                    byte: ByteOffset(u32::try_from(b).unwrap()),
                };
                let back = snap.to_logical(snap.to_layout(pos));
                assert_eq!(back, pos, "line {line_no} byte {b}");
            }
        }
    }

    #[test]
    fn wrap_boundary_prefers_downstream() {
        let doc = Document::from_text("aaaa bbbb cccc");
        let snap = engine(WrapMode::FixedColumn(5)).rebuild_all(&doc);
        assert!(snap.row_count() > 1);
        let rows: Vec<_> = snap.iter_rows().collect();
        let second_start = rows[1].start_byte;
        let pos = LogicalPos {
            line: LogicalLine(0),
            byte: second_start,
        };
        // The default (Downstream) is the start of the next row
        let down = snap.to_layout(pos);
        assert_eq!(down.row, LayoutRow(1));
        assert_eq!(down.col, Column(0));
        // Upstream is the end of the previous row
        let up = snap.to_layout_with_affinity(pos, Affinity::Upstream);
        assert_eq!(up.row, LayoutRow(0));
        assert_eq!(up.col.0, rows[0].width_cols);
    }

    #[test]
    fn to_logical_clamps_past_line_end() {
        let doc = Document::from_text("ab\ncd");
        let snap = engine(WrapMode::NoWrap).rebuild_all(&doc);
        let pos = snap.to_logical(LayoutPos {
            row: LayoutRow(0),
            col: Column(99),
        });
        assert_eq!(pos.line, LogicalLine(0));
        assert_eq!(pos.byte, ByteOffset(2)); // clamped to the end of the line
    }

    #[test]
    fn rows_of_line_maps_wrapped_lines() {
        let doc = Document::from_text("short\naaaaaaaaaaaa\nshort2");
        let snap = engine(WrapMode::FixedColumn(4)).rebuild_all(&doc);
        let r0 = snap.rows_of_line(LogicalLine(0));
        let r1 = snap.rows_of_line(LogicalLine(1));
        let r2 = snap.rows_of_line(LogicalLine(2));
        assert_eq!(r0.start, LayoutRow(0));
        assert_eq!(r0.end, r1.start);
        assert_eq!(r1.end, r2.start);
        assert_eq!(r2.end, LayoutRow(snap.row_count()));
        assert!(r1.end.0 - r1.start.0 > 1, "a long line is wrapped");
        // Each display row's source matches rows_of_line
        for row_no in 0..snap.row_count() {
            let row = snap.row(LayoutRow(row_no)).expect("row");
            let range = snap.rows_of_line(row.source);
            assert!(range.start.0 <= row_no && row_no < range.end.0);
            assert_eq!(row.wrap_index as u32, row_no - range.start.0);
        }
    }

    #[test]
    fn incremental_apply_matches_rebuild() {
        let mut doc = Document::from_text("aaa\nbbb\nccc\nddd\n");
        let mut eng = engine(WrapMode::NoWrap);
        eng.rebuild_all(&doc);

        // Insert into line 2 (line count unchanged)
        let delta = doc.edit(CharIndex(4)..CharIndex(4), "XX");
        let snap = eng.apply(&doc, &delta);
        assert_rows_eq(&snap, &engine(WrapMode::NoWrap).rebuild_all(&doc));

        // Insert a newline (line count +1)
        let delta = doc.edit(CharIndex(0)..CharIndex(0), "top\n");
        let snap = eng.apply(&doc, &delta);
        assert_rows_eq(&snap, &engine(WrapMode::NoWrap).rebuild_all(&doc));

        // Join lines (line count -1)
        let delta = doc.edit(CharIndex(3)..CharIndex(4), "");
        let snap = eng.apply(&doc, &delta);
        assert_rows_eq(&snap, &engine(WrapMode::NoWrap).rebuild_all(&doc));

        // Delete several lines at once
        let delta = doc.edit(CharIndex(0)..CharIndex(9), "");
        let snap = eng.apply(&doc, &delta);
        assert_rows_eq(&snap, &engine(WrapMode::NoWrap).rebuild_all(&doc));
    }

    #[test]
    fn incremental_apply_with_wrap() {
        let mut doc = Document::from_text("short\naaaa bbbb cccc dddd\nshort2\n");
        let mut eng = engine(WrapMode::FixedColumn(6));
        eng.rebuild_all(&doc);

        let delta = doc.edit(CharIndex(6)..CharIndex(6), "XYZ ");
        let snap = eng.apply(&doc, &delta);
        assert_rows_eq(&snap, &engine(WrapMode::FixedColumn(6)).rebuild_all(&doc));

        // An edit that changes the number of wraps (makes the line much longer)
        let delta = doc.edit(CharIndex(6)..CharIndex(6), "eeee ffff gggg hhhh ");
        let snap = eng.apply(&doc, &delta);
        assert_rows_eq(&snap, &engine(WrapMode::FixedColumn(6)).rebuild_all(&doc));

        // Delete across wrapped rows
        let delta = doc.edit(CharIndex(3)..CharIndex(20), "");
        let snap = eng.apply(&doc, &delta);
        assert_rows_eq(&snap, &engine(WrapMode::FixedColumn(6)).rebuild_all(&doc));
    }

    /// E-11: logical lines that did not change share their data (structural sharing).
    #[test]
    fn unchanged_lines_are_structurally_shared() {
        let mut doc = Document::from_text("aaa\nbbb\nccc\nddd\n");
        let mut eng = engine(WrapMode::NoWrap);
        let before = eng.rebuild_all(&doc);

        let delta = doc.edit(CharIndex(4)..CharIndex(4), "X");
        let after = eng.apply(&doc, &delta);

        // Unedited lines are the same Arc (pointer equality)
        for line in [0u32, 2, 3] {
            let a = before.line(LogicalLine(line)).expect("before line");
            let b = after.line(LogicalLine(line)).expect("after line");
            assert!(
                std::ptr::eq(a, b),
                "line {line} was duplicated (structural sharing is not working)"
            );
        }
        // Edited lines are separate objects
        let a = before.line(LogicalLine(1)).expect("before line");
        let b = after.line(LogicalLine(1)).expect("after line");
        assert!(!std::ptr::eq(a, b));
    }

    #[test]
    fn nowrap_row_count_equals_line_count() {
        let doc = Document::from_text("aaa\nbbb\nccc\n");
        let snap = engine(WrapMode::NoWrap).rebuild_all(&doc);
        assert_eq!(snap.row_count(), snap.line_count());
    }

    #[test]
    fn empty_document_has_one_row() {
        let doc = Document::new();
        let snap = engine(WrapMode::NoWrap).rebuild_all(&doc);
        assert_eq!(snap.line_count(), 1);
        assert_eq!(snap.row_count(), 1);
        assert!(snap.row(LayoutRow(0)).is_some());
    }
}
