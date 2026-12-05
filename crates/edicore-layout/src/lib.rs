//! # edicore-layout — Layout layer
//!
//! Responsible for deciding character widths, wrapping, and producing `LayoutSnapshot` (spec §5).
//!
//! - Width decisions treat the `unicode-width` tables as **authoritative** (spec §3.2)
//! - Wrapping happens only at grapheme cluster boundaries, with line-breaking rules (kinsoku)
//!   applied (spec §5.2)
//! - The Render layer reads only the immutable `LayoutSnapshot` this crate produces (P2)

// Test code is outside the coding rules (the rules check requires this exact list).
#![cfg_attr(
    test,
    allow(
        clippy::too_many_lines,
        clippy::excessive_nesting,
        clippy::too_many_arguments,
        clippy::fn_params_excessive_bools,
        clippy::struct_excessive_bools,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::print_stdout,
        clippy::print_stderr
    )
)]

mod metrics;
mod row;
mod snapshot;
mod store;
mod width;
mod wrap;

pub use edicore_text::{
    ByteOffset, CharIndex, Document, EditDelta, LineBreak, LogicalLine, LogicalPos,
};
pub use metrics::FontMetrics;
pub use row::{LineLayout, RowLayout, RowRef, LINE_RENDER_LIMIT};
pub use snapshot::{Affinity, LayoutSnapshot};
pub use width::{
    ambiguous_chars, char_columns, is_ambiguous, str_columns, tab_columns, AmbiguousWidth,
    WideAmbiguous,
};
pub use wrap::WrapMode;

use std::ops::Range;
use std::sync::Arc;

use store::LineStore;

/// Index of a display row (a row after wrapping). 0-based (spec §3.1).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub struct LayoutRow(pub u32);

/// Column. Half-width is 1, full-width is 2. A tab spans up to the next tab stop (spec §3.1).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub struct Column(pub u32);

/// Layout position (spec §3.1).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct LayoutPos {
    pub row: LayoutRow,
    pub col: Column,
}

/// Layout settings. Changing them requires `LayoutEngine::rebuild_all` (spec §5.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LayoutConfig {
    pub wrap: WrapMode,
    /// Tab stop width (columns). At least 1.
    pub tab_width: u32,
    /// How East Asian Ambiguous characters are treated. Defaults to full-width (spec §3.2).
    pub ambiguous: AmbiguousWidth,
    /// Viewport width (columns) used with `WrapMode::WindowWidth`.
    pub window_columns: u32,
    /// When wrapping, break before a word that does not fit (true), or at
    /// the column limit whatever is there (false), so every wrapped row
    /// fills to the edge. Kinsoku applies either way.
    pub word_wrap: bool,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        LayoutConfig {
            wrap: WrapMode::NoWrap,
            tab_width: 4,
            ambiguous: AmbiguousWidth::Full,
            window_columns: 80,
            word_wrap: true,
        }
    }
}

impl LayoutConfig {
    /// The wrap column actually applied. `None` = no wrapping.
    #[must_use]
    pub fn effective_wrap_columns(&self) -> Option<u32> {
        match self.wrap {
            WrapMode::NoWrap => None,
            WrapMode::FixedColumn(n) => Some(n.max(2)),
            WrapMode::WindowWidth => Some(self.window_columns.max(2)),
        }
    }

    /// Whether wrapping is enabled. When enabled, horizontal scrolling is disabled
    /// (spec §5.2 / E-12).
    #[must_use]
    pub fn is_wrapped(&self) -> bool {
        self.effective_wrap_columns().is_some()
    }
}

/// A range of logical lines that is folded and hidden (E-22).
///
/// `header` is the folded heading line and always stays visible. The hidden lines are
/// `header+1 ..= last`. With this shape, the line whose fold toggle was pressed in the
/// Gutter becomes `header` as is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FoldRange {
    pub header: LogicalLine,
    pub last: LogicalLine,
}

impl FoldRange {
    #[must_use]
    pub fn new(header: LogicalLine, last: LogicalLine) -> FoldRange {
        FoldRange { header, last }
    }

    /// Whether this contains the hidden logical line.
    #[must_use]
    pub fn hides(&self, line: LogicalLine) -> bool {
        line.0 > self.header.0 && line.0 <= self.last.0
    }

    /// Whether there are actually lines to hide (`header == last` makes folding pointless).
    #[must_use]
    pub fn is_effective(&self) -> bool {
        self.last.0 > self.header.0
    }

    /// Follows the lines when an edit shifts them (E-22).
    ///
    /// - Entirely after the edited range → shift as a whole
    /// - Overlaps the edited range → discard the fold (`None`). If only the range were kept
    ///   after the folded content was rewritten, the hidden lines would lose their meaning.
    /// - Entirely before the edited range → unchanged
    #[must_use]
    pub fn shifted(&self, dirty: Range<LogicalLine>, line_shift: i64) -> Option<FoldRange> {
        let dirty_start = dirty.start.0;
        let dirty_end = dirty.end.0;
        let shift = |v: u32| -> u32 { u32::try_from(i64::from(v) + line_shift).unwrap_or(0) };

        if self.last.0 < dirty_start {
            return Some(*self);
        }
        if self.header.0 >= dirty_end {
            let moved = FoldRange {
                header: LogicalLine(shift(self.header.0)),
                last: LogicalLine(shift(self.last.0)),
            };
            return moved.is_effective().then_some(moved);
        }
        None
    }
}

/// Layout engine (spec §5.3).
///
/// `apply` takes an `EditDelta`, rebuilds only the affected lines, and returns a new snapshot.
/// A full rebuild happens only in `rebuild_all`, on font / DPI / wrap setting changes.
///
/// It holds a sequence of `Arc<LineLayout>` per logical line. Lines an edit did not touch
/// share their data across snapshots, so the work done by `apply` is proportional to the
/// number of edited lines (E-11).
pub struct LayoutEngine {
    config: LayoutConfig,
    metrics: FontMetrics,
    store: Arc<LineStore>,
    layout_version: u64,
    doc_version: u64,
    /// Currently folded ranges. Kept in ascending order without overlaps (E-22).
    folds: Vec<FoldRange>,
    /// Whether `store` has at least one hidden line. A cache that makes the early exit of
    /// `apply_folds` O(1) (keeps the E-11 work guarantee).
    store_has_hidden: bool,
}

impl LayoutEngine {
    #[must_use]
    pub fn new(config: LayoutConfig, metrics: FontMetrics) -> LayoutEngine {
        LayoutEngine {
            config,
            metrics,
            store: Arc::new(LineStore::empty()),
            layout_version: 0,
            doc_version: 0,
            folds: Vec::new(),
            store_has_hidden: false,
        }
    }

    #[must_use]
    pub fn config(&self) -> &LayoutConfig {
        &self.config
    }

    #[must_use]
    pub fn metrics(&self) -> FontMetrics {
        self.metrics
    }

    /// Changes the settings. Call `rebuild_all` afterwards.
    pub fn set_config(&mut self, config: LayoutConfig) {
        self.config = config;
    }

    /// Font / DPI change. Call `rebuild_all` afterwards (spec §8.3).
    pub fn set_metrics(&mut self, metrics: FontMetrics) {
        self.metrics = metrics;
    }

    /// Applies a change of the viewport width (columns) (spec §5.2 / E-12).
    ///
    /// Re-layout is needed only with `WrapMode::WindowWidth`.
    /// Only when the wrap column actually changes does this `rebuild_all` and return a new
    /// snapshot; otherwise it returns `None` (avoids useless full rebuilds while resizing).
    pub fn set_window_columns(
        &mut self,
        doc: &Document,
        columns: u32,
    ) -> Option<Arc<LayoutSnapshot>> {
        let columns = columns.max(2);
        if self.config.window_columns == columns {
            return None;
        }
        let before = self.config.effective_wrap_columns();
        self.config.window_columns = columns;
        if before == self.config.effective_wrap_columns() {
            // NoWrap / FixedColumn: the wrap result is unaffected
            return None;
        }
        Some(self.rebuild_all(doc))
    }

    /// Currently folded ranges (E-22).
    #[must_use]
    pub fn folds(&self) -> &[FoldRange] {
        &self.folds
    }

    /// Replaces the fold ranges and rebuilds the display rows (E-22).
    ///
    /// No re-layout runs: the display row data stays shared and only the visibility flags
    /// are switched, so even for a 1,000,000-line document the work is limited to pointer
    /// operations proportional to the line count.
    pub fn set_folds(&mut self, folds: Vec<FoldRange>) -> Arc<LayoutSnapshot> {
        self.folds = normalize_folds(folds);
        self.apply_folds();
        self.finish_snapshot()
    }

    /// Toggles the fold of line `header` (E-22).
    ///
    /// The range to fold is decided by the caller (the layer that has syntax information).
    /// Specifying a line inside a fold again unfolds just that range.
    pub fn toggle_fold(&mut self, range: FoldRange) -> Arc<LayoutSnapshot> {
        let mut folds = self.folds.clone();
        match folds.iter().position(|f| f.header == range.header) {
            Some(i) => {
                folds.remove(i);
            }
            None => folds.push(range),
        }
        self.set_folds(folds)
    }

    /// Whether the logical line is folded and hidden.
    #[must_use]
    pub fn is_line_hidden(&self, line: LogicalLine) -> bool {
        self.folds.iter().any(|f| f.hides(line))
    }

    /// Re-apply the current fold set to the store's visibility flags.
    ///
    /// The "nothing folded, nothing was folded" case must cost nothing:
    /// `apply` runs this on every edit, and E-11 requires `apply` to be
    /// proportional to the edited lines, not to the document. Probing the
    /// store for a hidden line would walk all of them, turning a 1-line edit
    /// on a 100k-line file into a 100k-line scan — the exact regression
    /// `benches/incremental_layout.rs` exists to catch. `store_has_hidden`
    /// answers the same question in O(1).
    ///
    /// While folds ARE active the visibility pass is inherently O(lines);
    /// that cost is accepted, because a fold can hide a line anywhere.
    fn apply_folds(&mut self) {
        if self.folds.is_empty() && !self.store_has_hidden {
            return;
        }
        let folds = self.folds.clone();
        self.store = Arc::new(
            self.store
                .with_visibility(|line| folds.iter().any(|f| f.hides(LogicalLine(line)))),
        );
        self.store_has_hidden = !self.folds.is_empty();
    }

    /// Full rebuild on font / DPI / wrap setting changes (spec §5.3).
    pub fn rebuild_all(&mut self, doc: &Document) -> Arc<LayoutSnapshot> {
        let line_count = doc.line_count();
        let mut scratch = String::new();
        let lines: Vec<Arc<LineLayout>> = (0..line_count)
            .map(|line_no| Arc::new(self.layout_line(doc, LogicalLine(line_no), &mut scratch)))
            .collect();
        self.store = Arc::new(LineStore::from_lines(lines));
        // Freshly laid out lines are all visible until the folds go back on.
        self.store_has_hidden = false;
        self.doc_version = doc.version();
        self.apply_folds();
        self.finish_snapshot()
    }

    /// Takes an `EditDelta`, rebuilds only the affected lines, and returns a new snapshot
    /// (spec §5.3).
    ///
    /// The work is proportional to "re-laid-out logical lines + lines in affected chunks + chunk
    /// count" and does not depend on the line count of the whole document (E-11).
    pub fn apply(&mut self, doc: &Document, delta: &EditDelta) -> Arc<LayoutSnapshot> {
        let line_count = doc.line_count();
        let new_start = delta.dirty_lines.start.0.min(line_count);
        let new_end = delta.dirty_lines.end.0.min(line_count);
        // Range to replace on the old side. Map back to pre-edit line numbers
        let old_end = u32::try_from(
            (i64::from(delta.dirty_lines.end.0) - i64::from(delta.line_shift))
                .max(i64::from(new_start)),
        )
        .unwrap_or(new_start)
        .min(self.store.line_count());

        let mut scratch = String::new();
        let replacement: Vec<Arc<LineLayout>> = (new_start..new_end)
            .map(|line_no| Arc::new(self.layout_line(doc, LogicalLine(line_no), &mut scratch)))
            .collect();

        self.store = Arc::new(self.store.spliced(new_start..old_end, replacement));
        self.doc_version = delta.new_version;
        // E-22: rows shift under the folds, so the ranges have to move with
        // them — and a fold whose body was edited is dropped rather than
        // left pointing at unrelated lines.
        self.folds = normalize_folds(
            self.folds
                .iter()
                .filter_map(|f| f.shifted(delta.dirty_lines.clone(), i64::from(delta.line_shift)))
                .filter(|f| f.last.0 < line_count)
                .collect(),
        );
        self.apply_folds();
        self.finish_snapshot()
    }

    /// Layout of one logical line. `scratch` is reused as a temporary buffer for the line text.
    fn layout_line(&self, doc: &Document, line: LogicalLine, scratch: &mut String) -> LineLayout {
        scratch.clear();
        for chunk in doc.line(line).chunks() {
            scratch.push_str(chunk);
        }
        row::layout_logical_line(scratch, &self.config)
    }

    fn finish_snapshot(&mut self) -> Arc<LayoutSnapshot> {
        self.layout_version += 1;
        Arc::new(LayoutSnapshot::new(
            Arc::clone(&self.store),
            self.doc_version,
            self.layout_version,
            self.metrics,
            self.config,
        ))
    }
}

/// Normalizes fold ranges into ascending, non-overlapping order (E-22).
///
/// If overlapping ranges were kept, a line would stay hidden whichever one is unfolded.
/// Duplicates with the same `header` are also merged into the wider folded range.
fn normalize_folds(mut folds: Vec<FoldRange>) -> Vec<FoldRange> {
    folds.retain(FoldRange::is_effective);
    folds.sort_by_key(|f| (f.header.0, f.last.0));
    let mut out: Vec<FoldRange> = Vec::with_capacity(folds.len());
    for f in folds {
        match out.last_mut() {
            // Overlapping (or touching) ranges merge into the wider one.
            Some(prev) if f.header.0 <= prev.last.0 => {
                prev.last = LogicalLine(prev.last.0.max(f.last.0));
            }
            _ => out.push(f),
        }
    }
    out
}

/// Layout row range. Used to pass the visible range around.
pub type RowRange = Range<LayoutRow>;

#[cfg(test)]
mod tests {
    use super::*;
    use edicore_text::CharIndex;

    #[test]
    fn window_columns_change_only_rebuilds_for_window_wrap() {
        let doc = Document::from_text("aaaa bbbb cccc dddd eeee\n");

        // NoWrap: no rebuild needed even if the width changes
        let mut eng = LayoutEngine::new(LayoutConfig::default(), FontMetrics::headless());
        eng.rebuild_all(&doc);
        assert!(eng.set_window_columns(&doc, 20).is_none());

        // WindowWidth: the width change is reflected in wrapping (E-12)
        let mut eng = LayoutEngine::new(
            LayoutConfig {
                wrap: WrapMode::WindowWidth,
                window_columns: 80,
                ..LayoutConfig::default()
            },
            FontMetrics::headless(),
        );
        let wide = eng.rebuild_all(&doc);
        // No wrapping at 80 columns (2 rows = 1 body line + the empty line after the final newline)
        assert_eq!(wide.row_count(), wide.line_count());
        let narrow = eng.set_window_columns(&doc, 10).expect("rebuild on resize");
        assert!(narrow.row_count() > narrow.line_count());
        // Setting the same width again does not rebuild
        assert!(eng.set_window_columns(&doc, 10).is_none());
    }

    // ── E-21: cutting off rendering of huge lines ─────────────────────────────

    fn huge_line_doc(extra: usize) -> Document {
        let mut text = "x".repeat(LINE_RENDER_LIMIT + extra);
        text.push('\n');
        text.push_str("after\n");
        Document::from_text(&text)
    }

    #[test]
    fn a_huge_line_is_laid_out_only_up_to_the_limit() {
        let doc = huge_line_doc(4096);
        let mut eng = LayoutEngine::new(LayoutConfig::default(), FontMetrics::headless());
        let snap = eng.rebuild_all(&doc);

        let line = snap.line(LogicalLine(0)).expect("line 0");
        assert_eq!(line.truncated_at(), Some(LINE_RENDER_LIMIT as u32));
        let laid_out: usize = line.rows().iter().map(|r| r.text.len()).sum();
        assert_eq!(laid_out, LINE_RENDER_LIMIT);
        assert!(line.rows().last().expect("row").truncated);

        // Lines after the huge one are unaffected.
        let after = snap.line(LogicalLine(1)).expect("line 1");
        assert_eq!(after.truncated_at(), None);
        assert!(!after.rows().last().expect("row").truncated);
    }

    #[test]
    fn a_line_at_the_limit_is_not_marked_truncated() {
        let doc = huge_line_doc(0);
        let mut eng = LayoutEngine::new(LayoutConfig::default(), FontMetrics::headless());
        let snap = eng.rebuild_all(&doc);
        assert_eq!(snap.line(LogicalLine(0)).unwrap().truncated_at(), None);
    }

    #[test]
    fn caret_cannot_be_placed_past_the_truncation_point() {
        let doc = huge_line_doc(4096);
        let mut eng = LayoutEngine::new(LayoutConfig::default(), FontMetrics::headless());
        let snap = eng.rebuild_all(&doc);

        let past = LogicalPos {
            line: LogicalLine(0),
            byte: ByteOffset(LINE_RENDER_LIMIT as u32 + 1000),
        };
        let clamped = snap.clamp_logical(past);
        assert_eq!(clamped.byte, ByteOffset(LINE_RENDER_LIMIT as u32));
        // …and the layout conversion agrees rather than pointing off-screen.
        let layout = snap.to_layout(past);
        assert_eq!(snap.to_logical(layout).line, LogicalLine(0));
    }

    #[test]
    fn truncation_keeps_the_cut_on_a_char_boundary() {
        // A multi-byte character straddling the limit must not be split.
        let mut text = "a".repeat(LINE_RENDER_LIMIT - 1);
        text.push('あ'); // 3 bytes, crosses the limit
        text.push('\n');
        let doc = Document::from_text(&text);
        let mut eng = LayoutEngine::new(LayoutConfig::default(), FontMetrics::headless());
        let snap = eng.rebuild_all(&doc);
        let at = snap.line(LogicalLine(0)).unwrap().truncated_at().unwrap();
        assert_eq!(at as usize, LINE_RENDER_LIMIT - 1, "cut before the char");
    }

    // ── E-22: rebuilding display rows for folds ───────────────────────────────

    fn folded_engine() -> (Document, LayoutEngine) {
        let doc = Document::from_text("a\nb\nc\nd\ne\n");
        let mut eng = LayoutEngine::new(LayoutConfig::default(), FontMetrics::headless());
        eng.rebuild_all(&doc);
        (doc, eng)
    }

    #[test]
    fn folding_removes_the_hidden_rows_and_makes_line_numbers_skip() {
        let (_doc, mut eng) = folded_engine();
        let before = eng.finish_snapshot();
        let total = before.row_count();

        // Fold lines 2..=3 under header line 1.
        let snap = eng.set_folds(vec![FoldRange::new(LogicalLine(1), LogicalLine(3))]);
        assert_eq!(snap.row_count(), total - 2);
        assert_eq!(
            snap.line_count(),
            before.line_count(),
            "logical lines do not disappear"
        );

        // The visible rows jump straight from line 1 to line 4.
        let sources: Vec<u32> = snap.iter_rows().map(|r| r.source.0).collect();
        assert_eq!(sources, vec![0, 1, 4, 5]);

        assert!(snap.is_line_hidden(LogicalLine(2)));
        assert!(snap.is_line_hidden(LogicalLine(3)));
        assert!(!snap.is_line_hidden(LogicalLine(1)));
    }

    #[test]
    fn a_hidden_line_maps_to_an_empty_row_range() {
        let (_doc, mut eng) = folded_engine();
        let snap = eng.set_folds(vec![FoldRange::new(LogicalLine(1), LogicalLine(3))]);
        let range = snap.rows_of_line(LogicalLine(2));
        assert_eq!(range.start, range.end, "a hidden line has 0 display rows");
    }

    #[test]
    fn every_visible_row_round_trips_through_locate() {
        let (_doc, mut eng) = folded_engine();
        let snap = eng.set_folds(vec![FoldRange::new(LogicalLine(1), LogicalLine(3))]);
        for row_no in 0..snap.row_count() {
            let row = snap.row(LayoutRow(row_no)).expect("row");
            let range = snap.rows_of_line(row.source);
            assert!(
                range.start.0 <= row_no && row_no < range.end.0,
                "row {row_no} outside its line's range"
            );
            assert!(!snap.is_line_hidden(row.source));
        }
    }

    #[test]
    fn a_caret_inside_a_fold_is_clamped_to_a_visible_line() {
        let (_doc, mut eng) = folded_engine();
        let snap = eng.set_folds(vec![FoldRange::new(LogicalLine(1), LogicalLine(3))]);
        let inside = LogicalPos {
            line: LogicalLine(2),
            byte: ByteOffset(0),
        };
        let clamped = snap.clamp_logical(inside);
        assert_eq!(
            clamped.line,
            LogicalLine(1),
            "snap to the previous visible line"
        );
        // Converting to layout must land on a real row.
        let layout = snap.to_layout(inside);
        assert!(snap.row(layout.row).is_some());
    }

    #[test]
    fn unfolding_restores_every_row() {
        let (_doc, mut eng) = folded_engine();
        let before: Vec<u32> = eng
            .finish_snapshot()
            .iter_rows()
            .map(|r| r.source.0)
            .collect();
        eng.set_folds(vec![FoldRange::new(LogicalLine(1), LogicalLine(3))]);
        let after = eng.set_folds(Vec::new());
        let restored: Vec<u32> = after.iter_rows().map(|r| r.source.0).collect();
        assert_eq!(restored, before);
    }

    #[test]
    fn toggle_fold_is_its_own_inverse() {
        let (_doc, mut eng) = folded_engine();
        let range = FoldRange::new(LogicalLine(1), LogicalLine(3));
        let folded = eng.toggle_fold(range);
        assert_eq!(folded.row_count(), 4);
        let unfolded = eng.toggle_fold(range);
        assert_eq!(unfolded.row_count(), 6);
        assert!(eng.folds().is_empty());
    }

    #[test]
    fn overlapping_folds_are_merged() {
        let (_doc, mut eng) = folded_engine();
        eng.set_folds(vec![
            FoldRange::new(LogicalLine(1), LogicalLine(3)),
            FoldRange::new(LogicalLine(2), LogicalLine(4)),
            // Degenerate range: hides nothing.
            FoldRange::new(LogicalLine(0), LogicalLine(0)),
        ]);
        assert_eq!(eng.folds().len(), 1);
        assert_eq!(eng.folds()[0].header, LogicalLine(1));
        assert_eq!(eng.folds()[0].last, LogicalLine(4));
    }

    #[test]
    fn folds_follow_lines_inserted_above_them() {
        let mut doc = Document::from_text("a\nb\nc\nd\ne\n");
        let mut eng = LayoutEngine::new(LayoutConfig::default(), FontMetrics::headless());
        eng.rebuild_all(&doc);
        eng.set_folds(vec![FoldRange::new(LogicalLine(3), LogicalLine(4))]);

        // Insert a line at the very top: every fold moves down by one.
        let delta = doc.edit(CharIndex(0)..CharIndex(0), "top\n");
        let snap = eng.apply(&doc, &delta);

        assert_eq!(eng.folds().len(), 1);
        assert_eq!(eng.folds()[0].header, LogicalLine(4));
        assert_eq!(eng.folds()[0].last, LogicalLine(5));
        assert!(snap.is_line_hidden(LogicalLine(5)));
        assert!(!snap.is_line_hidden(LogicalLine(4)));
    }

    #[test]
    fn a_fold_whose_body_is_edited_is_dropped() {
        let mut doc = Document::from_text("a\nb\nc\nd\ne\n");
        let mut eng = LayoutEngine::new(LayoutConfig::default(), FontMetrics::headless());
        eng.rebuild_all(&doc);
        eng.set_folds(vec![FoldRange::new(LogicalLine(1), LogicalLine(3))]);

        // Edit inside the folded body: the range no longer describes
        // anything meaningful, so it is discarded rather than left to hide
        // unrelated lines.
        let delta = doc.edit(CharIndex(4)..CharIndex(5), "XY");
        let snap = eng.apply(&doc, &delta);
        assert!(eng.folds().is_empty());
        assert_eq!(snap.row_count(), snap.line_count());
    }

    /// E-11 + E-22: with no folds active, `apply` must not touch a line it
    /// did not edit. The fold pass sits on that path, so a probe like
    /// "does any line report hidden?" would quietly make every edit
    /// proportional to the document.
    #[test]
    fn apply_without_folds_shares_every_untouched_line() {
        let mut doc = Document::from_text("aaa\nbbb\nccc\nddd\neee\n");
        let mut eng = LayoutEngine::new(LayoutConfig::default(), FontMetrics::headless());
        let before = eng.rebuild_all(&doc);

        let delta = doc.edit(CharIndex(4)..CharIndex(4), "X");
        let after = eng.apply(&doc, &delta);

        for line in [0u32, 2, 3, 4] {
            let a = before.line(LogicalLine(line)).expect("before");
            let b = after.line(LogicalLine(line)).expect("after");
            assert!(
                std::ptr::eq(a, b),
                "line {line} was rebuilt (apply is not O(dirty))"
            );
        }
    }

    /// Re-applying an empty fold set over an already-unfolded store is a
    /// no-op: it must not rebuild the store just to set the same flags.
    #[test]
    fn clearing_folds_twice_does_not_rebuild_the_store() {
        let (_doc, mut eng) = folded_engine();
        eng.set_folds(vec![FoldRange::new(LogicalLine(1), LogicalLine(3))]);
        let cleared = eng.set_folds(Vec::new());
        let again = eng.set_folds(Vec::new());
        for line in 0..cleared.line_count() {
            let a = cleared.line(LogicalLine(line)).expect("cleared");
            let b = again.line(LogicalLine(line)).expect("again");
            assert!(std::ptr::eq(a, b), "line {line} was rebuilt for no reason");
        }
    }

    #[test]
    fn folding_does_not_relayout_the_untouched_lines() {
        let (_doc, mut eng) = folded_engine();
        let before = eng.finish_snapshot();
        let snap = eng.set_folds(vec![FoldRange::new(LogicalLine(1), LogicalLine(3))]);
        // Line 0 is outside the fold: its layout must be the same object.
        let a = before.line(LogicalLine(0)).expect("before");
        let b = snap.line(LogicalLine(0)).expect("after");
        assert!(
            std::ptr::eq(a, b),
            "a fold toggle must not rebuild unrelated lines"
        );
    }

    #[test]
    fn wrapped_config_disables_horizontal_scroll() {
        assert!(!LayoutConfig::default().is_wrapped());
        assert!(LayoutConfig {
            wrap: WrapMode::WindowWidth,
            ..LayoutConfig::default()
        }
        .is_wrapped());
    }
}
