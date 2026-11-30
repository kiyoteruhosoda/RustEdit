//! Building display rows (`RowLayout`) and logical line layouts (`LineLayout`) (spec §5.1).
//!
//! `RowLayout` **does not hold the logical line number it comes from**. A line's number is
//! known only from its position in the `Vec` of the owning `LineLayout`; inserting or deleting
//! lines only shifts `Vec` elements without touching the contents of the lines. This is what
//! makes structural sharing of `Arc<LineLayout>` work and `apply` O(dirty) (E-11).
//! [`RowRef`] hands rows to the render side together with their logical line number.

use std::ops::{Deref, Range};
use std::sync::Arc;

use edicore_text::{ByteOffset, LogicalLine};
use unicode_segmentation::GraphemeCursor;

use crate::width::{char_columns, tab_columns};
use crate::wrap::wrap_offsets;
use crate::{Column, LayoutConfig};

/// Upper limit on the number of bytes rendered per logical line (E-21).
///
/// Decided in `docs/edicore_spec_decisions_ja.md` #6. Even for a 10MB single-line JSON or a
/// minified file, layout and rendering stop after this first 1MiB. `Document` keeps holding
/// the whole text, so search, the DSL, and export are not affected by the
/// cutoff.
pub const LINE_RENDER_LIMIT: usize = 1024 * 1024;

/// Layout result of one display row (spec §5.1). Immutable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowLayout {
    /// Wrap index within the logical line (0 = first)
    pub wrap_index: u16,
    /// The actual string to display (before tab expansion)
    pub text: Box<str>,
    /// Start byte offset of this row within the logical line
    pub start_byte: ByteOffset,
    /// Byte position → column. Required for IME, rectangular selection, and hit testing.
    /// Has (UTF-8 length of the row + 1) elements; positions that are not char boundaries hold
    /// the value of the preceding char boundary. Converting any byte position to a column is O(1).
    pub col_of_byte: Box<[u32]>,
    /// Total number of columns in this row
    pub width_cols: u32,
    /// Indicates that the end of this display row is the cutoff position (E-21).
    /// The render side draws a cutoff marker here.
    pub truncated: bool,
}

impl RowLayout {
    /// Byte position within the row → column. O(1) (spec §5.1). Out-of-range values are clamped.
    #[must_use]
    pub fn col_at(&self, byte_in_row: usize) -> Column {
        let i = byte_in_row.min(self.col_of_byte.len() - 1);
        Column(self.col_of_byte[i])
    }

    /// Byte range within the logical line covered by this display row
    /// (`start_byte .. start_byte + text.len()`).
    #[must_use]
    pub fn byte_range(&self) -> Range<u32> {
        let end = self.start_byte.0 + u32::try_from(self.text.len()).unwrap_or(0);
        self.start_byte.0..end
    }

    /// Byte range **within the logical line** → column range of this display row
    /// (spec §5.1 / E-18).
    ///
    /// `None` if the range does not overlap this display row, or if it collapses to zero width.
    /// Search hits, syntax highlighting, and selections all use this single implementation
    /// (previously each source duplicated the same computation).
    #[must_use]
    pub fn cols_of_byte_range(&self, bytes: Range<u32>) -> Option<Range<Column>> {
        let row = self.byte_range();
        if bytes.end <= row.start || bytes.start >= row.end {
            return None;
        }
        let b0 = bytes.start.max(row.start) - row.start;
        let b1 = bytes.end.min(row.end) - row.start;
        let c0 = self.col_at(b0 as usize);
        let c1 = self.col_at(b1 as usize);
        (c0 < c1).then_some(c0..c1)
    }

    /// Column → byte position within the row. Binary search (spec §9.7).
    ///
    /// Returns the boundary byte of the grapheme cluster containing `col` (never inside a
    /// combining character or ZWJ sequence). If `col` is at or beyond the row's total columns,
    /// returns the end of the row (`text.len()`).
    #[must_use]
    pub fn byte_of_col(&self, col: Column) -> usize {
        if col.0 >= self.width_cols {
            return self.text.len();
        }
        // col_of_byte is monotonically non-decreasing. The last position at or below col is
        // the start of "the character containing col" (in a run of zero-width chars it
        // sticks to the end).
        let mut idx = self
            .col_of_byte
            .partition_point(|&c| c <= col.0)
            .saturating_sub(1);
        // Move back to a char boundary first, then to a grapheme cluster boundary
        while idx > 0 && !self.text.is_char_boundary(idx) {
            idx -= 1;
        }
        let mut cursor = GraphemeCursor::new(idx, self.text.len(), true);
        if !cursor.is_boundary(&self.text, 0).unwrap_or(true) {
            if let Ok(Some(b)) = cursor.prev_boundary(&self.text, 0) {
                idx = b;
            }
        }
        idx
    }

    /// The next grapheme cluster boundary after the given byte position. `text.len()` at or
    /// past the end of the row.
    #[must_use]
    pub fn next_grapheme_boundary(&self, byte: usize) -> usize {
        let byte = byte.min(self.text.len());
        let mut cursor = GraphemeCursor::new(byte, self.text.len(), true);
        match cursor.next_boundary(&self.text, 0) {
            Ok(Some(b)) => b,
            _ => self.text.len(),
        }
    }

    /// Layout invariants (spec §11.3). Always verified in debug builds.
    pub(crate) fn debug_validate(&self) {
        debug_assert_eq!(
            self.col_of_byte.len(),
            self.text.len() + 1,
            "col_of_byte.len() == text.len() + 1"
        );
        debug_assert!(
            self.col_of_byte.windows(2).all(|w| w[0] <= w[1]),
            "col_of_byte is monotonically non-decreasing"
        );
        debug_assert_eq!(
            self.width_cols,
            self.col_of_byte[self.text.len()],
            "width_cols == col_of_byte[text.len()]"
        );
    }
}

/// A reference to a display row with its logical line number attached.
///
/// It `Deref`s to `RowLayout`, so `row.text` / `row.col_at(..)` and so on can be written
/// directly. `row.source` is derived from the row's position.
#[derive(Clone, Copy, Debug)]
pub struct RowRef<'a> {
    /// The logical line it comes from
    pub source: LogicalLine,
    layout: &'a RowLayout,
}

impl<'a> RowRef<'a> {
    pub(crate) fn new(source: LogicalLine, layout: &'a RowLayout) -> RowRef<'a> {
        RowRef { source, layout }
    }

    /// The referenced `RowLayout`.
    #[must_use]
    pub fn layout(&self) -> &'a RowLayout {
        self.layout
    }
}

impl Deref for RowRef<'_> {
    type Target = RowLayout;

    fn deref(&self) -> &RowLayout {
        self.layout
    }
}

impl PartialEq for RowRef<'_> {
    fn eq(&self, other: &RowRef<'_>) -> bool {
        self.source == other.source && self.layout == other.layout
    }
}

impl Eq for RowRef<'_> {}

/// Layout of one logical line (its sequence of display rows after wrapping). Immutable.
///
/// Shared via `Arc`; logical lines that an edit did not change are reused as is across
/// snapshots (structural sharing. E-11).
///
/// `rows` is held in an `Arc` for folding (E-22). A change that only switches visibility
/// does not need to rebuild the display rows, and `LineLayout`s differing only in the flag
/// can share the same row sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineLayout {
    rows: Arc<[RowLayout]>,
    /// Logical line hidden by a fold (E-22). Treated as having 0 display rows.
    hidden: bool,
    /// Byte position within the logical line where the cutoff happened (E-21). `None` means
    /// the whole line is rendered.
    truncated_at: Option<u32>,
}

impl LineLayout {
    /// Display rows after wrapping. An empty slice for a folded line.
    #[must_use]
    pub fn rows(&self) -> &[RowLayout] {
        if self.hidden {
            &[]
        } else {
            &self.rows
        }
    }

    /// The actual display rows regardless of visibility. Used to restore them when unfolding.
    #[must_use]
    pub fn rows_unfolded(&self) -> &[RowLayout] {
        &self.rows
    }

    /// Number of display rows this logical line occupies. 0 if folded.
    #[must_use]
    pub fn row_count(&self) -> u32 {
        if self.hidden {
            0
        } else {
            u32::try_from(self.rows.len()).unwrap_or(1).max(1)
        }
    }

    #[must_use]
    pub fn is_hidden(&self) -> bool {
        self.hidden
    }

    /// Cutoff position (byte within the logical line). `None` means no cutoff (E-21).
    #[must_use]
    pub fn truncated_at(&self) -> Option<u32> {
        self.truncated_at
    }

    /// Byte length of the rendered part of the logical line. For a cut-off line, the cutoff
    /// position.
    #[must_use]
    pub fn visible_len(&self) -> u32 {
        match self.truncated_at {
            Some(at) => at,
            None => self.rows.last().map(|r| r.byte_range().end).unwrap_or(0),
        }
    }

    /// A copy with only the visibility replaced (E-22). The display row data is shared.
    #[must_use]
    pub(crate) fn with_hidden(&self, hidden: bool) -> LineLayout {
        LineLayout {
            rows: Arc::clone(&self.rows),
            hidden,
            truncated_at: self.truncated_at,
        }
    }
}

/// Lays out one logical line.
pub(crate) fn layout_logical_line(text: &str, config: &LayoutConfig) -> LineLayout {
    // E-21: a line over the limit has its layout itself cut off. Without cutting here,
    // a single 10MB line would allocate a `col_of_byte` with 10M elements.
    let (text, truncated_at) = if text.len() > LINE_RENDER_LIMIT {
        let cut = floor_char_boundary(text, LINE_RENDER_LIMIT);
        (&text[..cut], Some(u32::try_from(cut).unwrap_or(u32::MAX)))
    } else {
        (text, None)
    };

    let starts = wrap_offsets(text, config);
    let mut rows = Vec::with_capacity(starts.len());
    for (i, &start) in starts.iter().enumerate() {
        let end = starts.get(i + 1).copied().unwrap_or(text.len());
        let row_text = &text[start..end];
        rows.push(build_row(
            u16::try_from(i).unwrap_or(u16::MAX),
            row_text,
            start,
            config,
        ));
    }
    debug_assert!(!rows.is_empty(), "a logical line always yields a row");
    if truncated_at.is_some() {
        if let Some(last) = rows.last_mut() {
            last.truncated = true;
        }
    }
    LineLayout {
        rows: rows.into(),
        hidden: false,
        truncated_at,
    }
}

/// The nearest char boundary at or below `limit`, so as not to cut in the middle of UTF-8.
fn floor_char_boundary(text: &str, limit: usize) -> usize {
    let mut cut = limit.min(text.len());
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    cut
}

fn build_row(wrap_index: u16, text: &str, start_byte: usize, config: &LayoutConfig) -> RowLayout {
    let mut col_of_byte = vec![0u32; text.len() + 1];
    let mut col = 0u32;
    let mut byte = 0usize;
    for ch in text.chars() {
        let len = ch.len_utf8();
        // Store the current column at char boundaries, and the preceding boundary's value
        // (= the same value) at non-boundaries
        for slot in &mut col_of_byte[byte..byte + len] {
            *slot = col;
        }
        col += if ch == '\t' {
            tab_columns(col, config.tab_width)
        } else {
            char_columns(ch, config.ambiguous)
        };
        byte += len;
    }
    col_of_byte[text.len()] = col;

    let row = RowLayout {
        wrap_index,
        text: text.into(),
        start_byte: ByteOffset(u32::try_from(start_byte).unwrap_or(u32::MAX)),
        col_of_byte: col_of_byte.into_boxed_slice(),
        width_cols: col,
        truncated: false,
    };
    row.debug_validate();
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::width::AmbiguousWidth;
    use crate::wrap::WrapMode;

    fn cfg() -> LayoutConfig {
        LayoutConfig {
            wrap: WrapMode::NoWrap,
            tab_width: 4,
            ambiguous: AmbiguousWidth::Full,
            window_columns: 80,
            word_wrap: true,
        }
    }

    #[test]
    fn col_of_byte_ascii() {
        let line = layout_logical_line("abc", &cfg());
        assert_eq!(line.rows().len(), 1);
        let r = &line.rows()[0];
        assert_eq!(&*r.col_of_byte, &[0, 1, 2, 3]);
        assert_eq!(r.width_cols, 3);
    }

    #[test]
    fn col_of_byte_multibyte() {
        // "あa" = 3 bytes + 1 byte. Non-boundaries (1,2) hold the preceding boundary's value 0
        let line = layout_logical_line("あa", &cfg());
        let r = &line.rows()[0];
        assert_eq!(&*r.col_of_byte, &[0, 0, 0, 2, 3]);
        assert_eq!(r.width_cols, 3);
    }

    #[test]
    fn col_of_byte_tab() {
        let line = layout_logical_line("a\tb", &cfg());
        let r = &line.rows()[0];
        assert_eq!(&*r.col_of_byte, &[0, 1, 4, 5]);
        assert_eq!(r.width_cols, 5);
    }

    #[test]
    fn byte_of_col_roundtrip() {
        let line = layout_logical_line("aあ\tz", &cfg());
        let r = &line.rows()[0];
        // a=col 0, あ=cols 1..3, tab=cols 3..4 (next stop 4), z=col 4
        assert_eq!(r.byte_of_col(Column(0)), 0);
        assert_eq!(r.byte_of_col(Column(1)), 1); // start of あ
        assert_eq!(r.byte_of_col(Column(2)), 1); // column inside あ → rounded to the char start
        assert_eq!(r.byte_of_col(Column(3)), 4); // start of tab
        assert_eq!(r.byte_of_col(Column(99)), r.text.len());
    }

    #[test]
    fn empty_line_still_produces_one_row() {
        let line = layout_logical_line("", &cfg());
        assert_eq!(line.row_count(), 1);
        assert_eq!(line.rows()[0].width_cols, 0);
    }

    #[test]
    fn wrapped_rows_have_grapheme_start_bytes() {
        let mut c = cfg();
        c.wrap = WrapMode::FixedColumn(4);
        let text = "あいうえお";
        let line = layout_logical_line(text, &c);
        assert!(line.rows().len() > 1);
        for (i, r) in line.rows().iter().enumerate() {
            assert_eq!(r.wrap_index as usize, i);
            // start_byte of a wrapped row is a grapheme boundary (spec §11.3)
            assert!(text.is_char_boundary(r.start_byte.0 as usize));
        }
    }

    /// E-18: the single implementation of byte range → column range.
    #[test]
    fn cols_of_byte_range_clips_to_row() {
        let mut c = cfg();
        c.wrap = WrapMode::FixedColumn(4);
        let line = layout_logical_line("abcdefgh", &c);
        let r1 = &line.rows()[1]; // "efgh" (start_byte 4)
        assert_eq!(r1.start_byte, ByteOffset(4));
        // Logical line bytes 2..6 → 4..6 in this row = cols 0..2
        assert_eq!(r1.cols_of_byte_range(2..6), Some(Column(0)..Column(2)));
        // Non-overlapping range
        assert_eq!(r1.cols_of_byte_range(0..4), None);
        assert_eq!(r1.cols_of_byte_range(8..12), None);
        // Range that collapses to zero width
        assert_eq!(r1.cols_of_byte_range(5..5), None);
    }
}
