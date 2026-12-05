//! Search-hit background (layer 2; spec §6.4).
//!
//! It holds all hits, but `collect` **cuts out the visible range by binary search
//! internally** (the constraint of spec §6.6).
//!
//! Conversion from byte range → column range is consolidated in
//! `RowLayout::cols_of_byte_range` (E-18). Cutting into wrapped rows and rounding at
//! non-character boundaries are not rewritten per source.

use std::ops::Range;

use edicore_layout::{LayoutRow, LayoutSnapshot};
use edicore_text::{ByteOffset, LogicalLine};

use super::VersionedState;
use crate::decoration::{layer, Decoration, DecorationSource};
use crate::geometry::Rgba;
use crate::style::TextStyle;

/// One search hit (a byte range within a logical line).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub line: LogicalLine,
    pub bytes: Range<ByteOffset>,
}

/// Search-hit background.
pub struct SearchHitSource {
    /// Sorted by ascending `line`
    hits: VersionedState<Vec<SearchHit>>,
    color: Rgba,
}

impl SearchHitSource {
    #[must_use]
    pub fn new(color: Rgba) -> SearchHitSource {
        SearchHitSource {
            hits: VersionedState::new(Vec::new()),
            color,
        }
    }

    /// Replaces all hits (pushed from the worker; spec §2.3).
    pub fn set_hits(&self, mut hits: Vec<SearchHit>) {
        hits.sort_by_key(|h| (h.line, h.bytes.start));
        self.hits.set(hits);
    }

    pub fn clear(&self) {
        self.hits.update(|h| {
            if h.is_empty() {
                return false;
            }
            h.clear();
            true
        });
    }

    /// Logical lines that have hits (for the Overview marks; E-9).
    #[must_use]
    pub fn hit_lines(&self) -> Vec<LogicalLine> {
        self.hits
            .with(|hits| {
                let mut lines: Vec<LogicalLine> = hits.iter().map(|h| h.line).collect();
                lines.dedup();
                lines
            })
            .unwrap_or_default()
    }
}

impl DecorationSource for SearchHitSource {
    fn layer(&self) -> u8 {
        layer::SELECTION
    }

    #[expect(clippy::excessive_nesting, reason = "legacy")]
    fn collect(&self, snap: &LayoutSnapshot, rows: Range<LayoutRow>, out: &mut Vec<Decoration>) {
        self.hits.with(|hits| {
            if hits.is_empty() {
                return;
            }
            let style = TextStyle {
                bg: Some(self.color),
                ..TextStyle::default()
            };
            for row_no in rows.start.0..rows.end.0 {
                let Some(row) = snap.row(LayoutRow(row_no)) else {
                    continue;
                };
                // Cut out this logical line's hits by binary search
                let lo = hits.partition_point(|h| h.line < row.source);
                let hi = hits.partition_point(|h| h.line <= row.source);
                for hit in &hits[lo..hi] {
                    if let Some(cols) = row.cols_of_byte_range(hit.bytes.start.0..hit.bytes.end.0) {
                        out.push(Decoration::span(LayoutRow(row_no), cols, style));
                    }
                }
            }
        });
    }

    fn version(&self) -> u64 {
        self.hits.version()
    }
}
