//! Shared store of logical line layouts (spec §5.3 / E-11).
//!
//! # Why split into chunks
//!
//! `LayoutSnapshot` must be immutable (P2), so every `apply` needs a new line container.
//! Doing this with a flat `Vec<Arc<LineLayout>>` means even a one-line edit clones an `Arc`
//! for every line (= an atomic refcount increment and a cache miss each), which takes about
//! 1ms for 100,000 lines.
//!
//! So logical lines are grouped into chunks of a few hundred lines, and the chunks themselves
//! are shared via `Arc`. A one-line edit rebuilds only "the one chunk containing that line" and
//! "the chunk array + index (element count = chunk count)", so the work no longer depends on
//! the line count of the whole document.
//!
//! # Index
//!
//! Holds a two-level prefix sum.
//!
//! - Store: logical line number / display row number at the start of each chunk
//! - Chunk: first display row number of each logical line in the chunk (relative)
//!
//! Both logical line → display row and display row → logical line take two binary searches.

use std::ops::Range;
use std::sync::Arc;

use crate::row::LineLayout;

/// Target line count of a chunk after splitting.
const CHUNK_TARGET: usize = 512;
/// Chunks larger than this are split.
const CHUNK_MAX: usize = 1024;
/// Chunks smaller than this are merged with an adjacent chunk (except the last chunk).
const CHUNK_MIN: usize = 128;

/// A run of consecutive logical lines. Immutable.
#[derive(Debug)]
pub(crate) struct Chunk {
    lines: Box<[Arc<LineLayout>]>,
    /// First display row number of each logical line in the chunk (relative to the chunk start).
    /// Has `lines.len() + 1` elements.
    row_starts: Box<[u32]>,
}

impl Chunk {
    fn new(lines: Vec<Arc<LineLayout>>) -> Chunk {
        let mut row_starts = Vec::with_capacity(lines.len() + 1);
        let mut acc = 0u32;
        for line in &lines {
            row_starts.push(acc);
            acc = acc.saturating_add(line.row_count());
        }
        row_starts.push(acc);
        Chunk {
            lines: lines.into_boxed_slice(),
            row_starts: row_starts.into_boxed_slice(),
        }
    }

    fn line_count(&self) -> u32 {
        u32::try_from(self.lines.len()).unwrap_or(u32::MAX)
    }

    fn row_count(&self) -> u32 {
        self.row_starts.last().copied().unwrap_or(0)
    }

    /// Display row relative to the chunk → (logical line relative to the chunk, wrap index).
    fn locate_row(&self, rel_row: u32) -> Option<(u32, u32)> {
        if rel_row >= self.row_count() {
            return None;
        }
        // row_starts is monotonically non-decreasing. A folded logical line has 0 display rows,
        // so it has the same start value as its neighbors (E-22). `partition_point` returns
        // the last position at or below `rel_row`, so even with equal values in a row,
        // "the line whose display rows actually start there" is chosen.
        let idx = self
            .row_starts
            .partition_point(|&s| s <= rel_row)
            .saturating_sub(1);
        let start = self.row_starts.get(idx).copied().unwrap_or(0);
        Some((u32::try_from(idx).unwrap_or(0), rel_row - start))
    }
}

/// Immutable line store. Shared by `LayoutSnapshot`.
#[derive(Debug)]
pub(crate) struct LineStore {
    chunks: Box<[Arc<Chunk>]>,
    /// Logical line number at the start of each chunk. Has `chunks.len() + 1` elements
    line_starts: Box<[u32]>,
    /// Display row number at the start of each chunk. Has `chunks.len() + 1` elements
    row_starts: Box<[u32]>,
}

impl LineStore {
    /// Empty store.
    pub(crate) fn empty() -> LineStore {
        LineStore::from_chunks(Vec::new())
    }

    /// Rebuilds from all lines (for `rebuild_all`).
    pub(crate) fn from_lines(lines: Vec<Arc<LineLayout>>) -> LineStore {
        LineStore::from_chunks(build_chunks(lines))
    }

    fn from_chunks(chunks: Vec<Arc<Chunk>>) -> LineStore {
        let mut line_starts = Vec::with_capacity(chunks.len() + 1);
        let mut row_starts = Vec::with_capacity(chunks.len() + 1);
        let mut lines = 0u32;
        let mut rows = 0u32;
        for chunk in &chunks {
            line_starts.push(lines);
            row_starts.push(rows);
            lines = lines.saturating_add(chunk.line_count());
            rows = rows.saturating_add(chunk.row_count());
        }
        line_starts.push(lines);
        row_starts.push(rows);
        LineStore {
            chunks: chunks.into_boxed_slice(),
            line_starts: line_starts.into_boxed_slice(),
            row_starts: row_starts.into_boxed_slice(),
        }
    }

    pub(crate) fn line_count(&self) -> u32 {
        self.line_starts.last().copied().unwrap_or(0)
    }

    pub(crate) fn row_count(&self) -> u32 {
        self.row_starts.last().copied().unwrap_or(0)
    }

    /// Layout of a logical line. `None` if out of range.
    pub(crate) fn line(&self, line: u32) -> Option<&Arc<LineLayout>> {
        let c = self.chunk_of_line(line)?;
        let rel = line - self.line_starts[c];
        self.chunks[c].lines.get(rel as usize)
    }

    /// First display row number of a logical line. Out of range clamps to the total display
    /// row count.
    pub(crate) fn row_start_of_line(&self, line: u32) -> u32 {
        let Some(c) = self.chunk_of_line(line) else {
            return self.row_count();
        };
        let rel = (line - self.line_starts[c]) as usize;
        self.row_starts[c] + self.chunks[c].row_starts.get(rel).copied().unwrap_or(0)
    }

    /// Display row number → (logical line number, wrap index). `None` if out of range.
    pub(crate) fn locate_row(&self, row: u32) -> Option<(u32, u32)> {
        if row >= self.row_count() {
            return None;
        }
        let c = self
            .row_starts
            .partition_point(|&s| s <= row)
            .saturating_sub(1);
        let chunk = self.chunks.get(c)?;
        let (rel_line, wrap) = chunk.locate_row(row - self.row_starts[c])?;
        Some((self.line_starts[c] + rel_line, wrap))
    }

    /// Iterates over all logical lines.
    pub(crate) fn iter_lines(&self) -> impl Iterator<Item = &Arc<LineLayout>> + '_ {
        self.chunks.iter().flat_map(|c| c.lines.iter())
    }

    /// Returns a new store with the `lines` range replaced by `replacement`.
    ///
    /// Untouched chunks share their `Arc`, so the work is proportional to
    /// "lines in affected chunks + replaced lines + chunk count".
    pub(crate) fn spliced(
        &self,
        lines: Range<u32>,
        replacement: Vec<Arc<LineLayout>>,
    ) -> LineStore {
        let total = self.line_count();
        let start = lines.start.min(total);
        let end = lines.end.clamp(start, total);
        let n_chunks = self.chunks.len();

        // Affected chunk range [c0, c1)
        let mut c0 = self.chunk_of_line(start).unwrap_or(n_chunks);
        let mut c1 = if end > start {
            self.chunk_of_line(end - 1).map_or(n_chunks, |c| c + 1)
        } else {
            (c0 + 1).min(n_chunks)
        };
        c1 = c1.clamp(c0, n_chunks);

        let mut flat: Vec<Arc<LineLayout>> = Vec::new();
        if c0 < c1 {
            let head = (start - self.line_starts[c0]) as usize;
            flat.extend(self.chunks[c0].lines[..head].iter().cloned());
        }
        flat.extend(replacement);
        if c0 < c1 {
            let last = c1 - 1;
            let tail = end.saturating_sub(self.line_starts[last]) as usize;
            let lines_of_last = &self.chunks[last].lines;
            flat.extend(
                lines_of_last[tail.min(lines_of_last.len())..]
                    .iter()
                    .cloned(),
            );
        }

        // Absorb an adjacent chunk if needed so that no chunk is too small
        while flat.len() < CHUNK_MIN && (c0 > 0 || c1 < n_chunks) {
            if c0 > 0 {
                c0 -= 1;
                let head: Vec<Arc<LineLayout>> = self.chunks[c0].lines.to_vec();
                flat.splice(0..0, head);
            } else {
                flat.extend(self.chunks[c1].lines.iter().cloned());
                c1 += 1;
            }
        }

        let rebuilt = build_chunks(flat);
        let mut chunks = Vec::with_capacity(n_chunks - (c1 - c0) + rebuilt.len());
        chunks.extend(self.chunks[..c0].iter().cloned());
        chunks.extend(rebuilt);
        chunks.extend(self.chunks[c1..].iter().cloned());
        LineStore::from_chunks(chunks)
    }

    /// Returns a new store with each logical line's visibility redecided by `is_hidden` (E-22).
    ///
    /// Toggling a fold does not change the layout itself, so the display row data stays
    /// shared via `Arc` and only the visibility flags are replaced. Lines whose visibility
    /// does not change share the whole `Arc<LineLayout>`, so the work is pointer operations
    /// proportional to the line count, and no re-layout runs at all.
    pub(crate) fn with_visibility(&self, is_hidden: impl Fn(u32) -> bool) -> LineStore {
        let lines: Vec<Arc<LineLayout>> = self
            .iter_lines()
            .enumerate()
            .map(|(i, line)| {
                let hidden = is_hidden(u32::try_from(i).unwrap_or(u32::MAX));
                if line.is_hidden() == hidden {
                    Arc::clone(line)
                } else {
                    Arc::new(line.with_hidden(hidden))
                }
            })
            .collect();
        LineStore::from_lines(lines)
    }

    /// Chunk number containing the logical line. `None` if out of range.
    fn chunk_of_line(&self, line: u32) -> Option<usize> {
        if line >= self.line_count() {
            return None;
        }
        Some(
            self.line_starts
                .partition_point(|&s| s <= line)
                .saturating_sub(1),
        )
    }

    /// Invariants. Only `debug_assert!`, so this is effectively empty in release builds.
    pub(crate) fn debug_validate(&self) {
        debug_assert_eq!(self.line_starts.len(), self.chunks.len() + 1);
        debug_assert_eq!(self.row_starts.len(), self.chunks.len() + 1);
        for (i, chunk) in self.chunks.iter().enumerate() {
            debug_assert!(!chunk.lines.is_empty(), "never create an empty chunk");
            debug_assert!(chunk.lines.len() <= CHUNK_MAX, "chunk exceeds CHUNK_MAX");
            debug_assert_eq!(
                self.line_starts[i + 1] - self.line_starts[i],
                chunk.line_count()
            );
            debug_assert_eq!(
                self.row_starts[i + 1] - self.row_starts[i],
                chunk.row_count()
            );
        }
    }
}

/// Splits a flat line sequence into chunks of the target size.
fn build_chunks(lines: Vec<Arc<LineLayout>>) -> Vec<Arc<Chunk>> {
    if lines.is_empty() {
        return Vec::new();
    }
    let n = lines.len();
    // At or below CHUNK_MAX, keep a single chunk (so simple appends do not churn the split)
    let parts = if n <= CHUNK_MAX {
        1
    } else {
        n.div_ceil(CHUNK_TARGET)
    };
    let per = n.div_ceil(parts);
    let mut out = Vec::with_capacity(parts);
    let mut it = lines.into_iter();
    for _ in 0..parts {
        let part: Vec<Arc<LineLayout>> = it.by_ref().take(per).collect();
        if part.is_empty() {
            break;
        }
        out.push(Arc::new(Chunk::new(part)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::row::layout_logical_line;
    use crate::LayoutConfig;

    fn line(text: &str) -> Arc<LineLayout> {
        Arc::new(layout_logical_line(text, &LayoutConfig::default()))
    }

    fn store_of(texts: &[&str]) -> LineStore {
        LineStore::from_lines(texts.iter().map(|t| line(t)).collect())
    }

    fn texts_of(store: &LineStore) -> Vec<String> {
        store
            .iter_lines()
            .map(|l| {
                l.rows()
                    .iter()
                    .map(|r| r.text.to_string())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .collect()
    }

    #[test]
    fn splice_matches_vec_semantics() {
        let base: Vec<String> = (0..2000).map(|i| format!("line{i}")).collect();
        let refs: Vec<&str> = base.iter().map(String::as_str).collect();
        let store = store_of(&refs);
        store.debug_validate();
        assert_eq!(store.line_count(), 2000);

        for (range, repl) in [
            (0u32..1u32, vec!["X"]),
            (500..503, vec!["A", "B"]),
            (1999..2000, vec![]),
            (10..10, vec!["ins1", "ins2"]),
            (0..2000, vec!["only"]),
        ] {
            let mut expect: Vec<String> = base.clone();
            expect.splice(
                range.start as usize..range.end as usize,
                repl.iter().map(|s| (*s).to_owned()),
            );
            let got = store.spliced(range.clone(), repl.iter().map(|t| line(t)).collect());
            got.debug_validate();
            assert_eq!(texts_of(&got), expect, "range {range:?}");
            assert_eq!(got.line_count() as usize, expect.len());
        }
    }

    #[test]
    fn repeated_single_line_inserts_stay_balanced() {
        let base: Vec<String> = (0..3000).map(|i| format!("line{i}")).collect();
        let refs: Vec<&str> = base.iter().map(String::as_str).collect();
        let mut store = store_of(&refs);
        for i in 0..200u32 {
            store = store.spliced(1500 + i..1500 + i, vec![line("new")]);
            store.debug_validate();
        }
        assert_eq!(store.line_count(), 3200);
        // The chunk count is not excessive relative to the line count
        assert!(store.chunks.len() <= 3200 / CHUNK_MIN + 2);
    }

    #[test]
    fn mass_deletion_keeps_chunks_compact() {
        let base: Vec<String> = (0..5000).map(|i| format!("line{i}")).collect();
        let refs: Vec<&str> = base.iter().map(String::as_str).collect();
        let mut store = store_of(&refs);
        store = store.spliced(10..4990, Vec::new());
        store.debug_validate();
        assert_eq!(store.line_count(), 20);
        assert!(
            store.chunks.len() <= 2,
            "not merged: {}",
            store.chunks.len()
        );
    }

    #[test]
    fn locate_row_roundtrips_with_wrapping() {
        let cfg = LayoutConfig {
            wrap: crate::WrapMode::FixedColumn(4),
            ..LayoutConfig::default()
        };
        let lines: Vec<Arc<LineLayout>> = (0..1500)
            .map(|i| {
                let text = if i % 3 == 0 {
                    "aaaaaaaaaaaa".to_owned()
                } else {
                    format!("s{i}")
                };
                Arc::new(layout_logical_line(&text, &cfg))
            })
            .collect();
        let store = LineStore::from_lines(lines);
        store.debug_validate();

        for row in 0..store.row_count() {
            let (line, wrap) = store.locate_row(row).expect("locate");
            assert_eq!(store.row_start_of_line(line) + wrap, row);
        }
        assert!(store.locate_row(store.row_count()).is_none());
    }
}
