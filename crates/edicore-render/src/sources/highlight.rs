//! Syntax highlighting (layer 3; spec §9.3).
//!
//! `HighlightMap` is a per-line list of `(byte range, style)`. It receives the worker
//! thread's parse results by swapping an `Arc`, and `collect` converts them into column
//! ranges and emits `Span`s. **Unparsed lines are drawn with the default style (plain)
//! and do not wait for parsing** (P5). The tree-sitter hookup lives in edicore-syntax.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use edicore_layout::{LayoutRow, LayoutSnapshot};

use super::VersionedState;
use crate::decoration::{layer, Decoration, DecorationSource};
use crate::style::TextStyle;

/// Line number → that line's highlights (byte ranges within the line and styles).
pub type HighlightMap = HashMap<u32, Vec<(Range<u32>, TextStyle)>>;

/// Highlight source.
pub struct HighlightMapSource {
    map: VersionedState<Arc<HighlightMap>>,
}

impl Default for HighlightMapSource {
    fn default() -> Self {
        Self::new()
    }
}

impl HighlightMapSource {
    #[must_use]
    pub fn new() -> HighlightMapSource {
        HighlightMapSource {
            map: VersionedState::new(Arc::new(HighlightMap::new())),
        }
    }

    /// Takes in what the worker finished. Only swaps the `Arc` (spec §2.3 / §9.3).
    pub fn replace(&self, map: Arc<HighlightMap>) {
        self.map.set(map);
    }
}

impl DecorationSource for HighlightMapSource {
    fn layer(&self) -> u8 {
        layer::TEXT
    }

    fn collect(&self, snap: &LayoutSnapshot, rows: Range<LayoutRow>, out: &mut Vec<Decoration>) {
        let Some(map) = self.map.get() else {
            return;
        };
        if map.is_empty() {
            return;
        }
        for row_no in rows.start.0..rows.end.0 {
            let Some(row) = snap.row(LayoutRow(row_no)) else {
                continue;
            };
            let Some(ranges) = map.get(&row.source.0) else {
                continue; // Unparsed lines stay plain (spec §9.3)
            };
            for (bytes, style) in ranges {
                // Byte range → column range is consolidated into one implementation (E-18)
                if let Some(cols) = row.cols_of_byte_range(bytes.clone()) {
                    out.push(Decoration::span(LayoutRow(row_no), cols, *style));
                }
            }
        }
    }

    fn version(&self) -> u64 {
        self.map.version()
    }
}
