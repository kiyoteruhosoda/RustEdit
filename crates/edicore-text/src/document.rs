//! Rope buffer and edit operations (spec §4).

use std::ops::Range;
use std::time::{SystemTime, UNIX_EPOCH};

use ropey::{Rope, RopeSlice};

use crate::line_break::{line_breaks, ALL_LINE_BREAKS};
use crate::undo::{EditRecord, UndoStack};
use crate::{CharIndex, EditDelta, LineBreak, LogicalLine};

/// Line ending policy (spec §4.3).
///
/// Mixed files are kept as is and only a warning is reported (no automatic unification).
///
/// The set of recognized line breaks matches `ropey`'s line splitting rules (E-16). Besides
/// CR/LF/CRLF, VT / FF / NEL / LS / PS also count as kinds of line break. A file where these
/// coexist with LF also affects `ropey`'s line numbers, so it is warned about as `Mixed`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LineEndingPolicy {
    Crlf,
    Lf,
    Cr,
    Vt,
    Ff,
    Nel,
    Ls,
    Ps,
    /// Several kinds of line break are mixed. The caller only shows a warning and does not
    /// rewrite the content.
    Mixed,
}

impl LineEndingPolicy {
    /// Scans the whole text and determines the line ending policy.
    /// Returns the platform default (`Lf`) if there is no line break at all.
    #[must_use]
    pub fn detect(text: &str) -> LineEndingPolicy {
        let mut seen = [false; ALL_LINE_BREAKS.len()];
        for (_, br) in line_breaks(text) {
            seen[break_index(br)] = true;
        }
        let mut found: Option<LineBreak> = None;
        for (idx, kind) in ALL_LINE_BREAKS.iter().enumerate() {
            if !seen[idx] {
                continue;
            }
            if found.is_some() {
                return LineEndingPolicy::Mixed;
            }
            found = Some(*kind);
        }
        match found {
            None => LineEndingPolicy::Lf,
            Some(br) => LineEndingPolicy::from_break(br),
        }
    }

    /// The policy corresponding to a single kind of line break.
    #[must_use]
    pub fn from_break(br: LineBreak) -> LineEndingPolicy {
        match br {
            LineBreak::Lf => LineEndingPolicy::Lf,
            LineBreak::Crlf => LineEndingPolicy::Crlf,
            LineBreak::Cr => LineEndingPolicy::Cr,
            LineBreak::Vt => LineEndingPolicy::Vt,
            LineBreak::Ff => LineEndingPolicy::Ff,
            LineBreak::Nel => LineEndingPolicy::Nel,
            LineBreak::Ls => LineEndingPolicy::Ls,
            LineBreak::Ps => LineEndingPolicy::Ps,
        }
    }

    /// The string written when inserting a new line break.
    ///
    /// `Mixed` follows the no-automatic-unification policy (spec §4.3), so it returns the
    /// default `LF`.
    #[must_use]
    pub fn insert_text(self) -> &'static str {
        match self {
            LineEndingPolicy::Crlf => LineBreak::Crlf.as_str(),
            LineEndingPolicy::Cr => LineBreak::Cr.as_str(),
            LineEndingPolicy::Vt => LineBreak::Vt.as_str(),
            LineEndingPolicy::Ff => LineBreak::Ff.as_str(),
            LineEndingPolicy::Nel => LineBreak::Nel.as_str(),
            LineEndingPolicy::Ls => LineBreak::Ls.as_str(),
            LineEndingPolicy::Ps => LineBreak::Ps.as_str(),
            LineEndingPolicy::Lf | LineEndingPolicy::Mixed => LineBreak::Lf.as_str(),
        }
    }
}

/// Position within `ALL_LINE_BREAKS`. Covered exhaustively by `match`, so nothing is missed.
fn break_index(br: LineBreak) -> usize {
    match br {
        LineBreak::Crlf => 0,
        LineBreak::Lf => 1,
        LineBreak::Cr => 2,
        LineBreak::Vt => 3,
        LineBreak::Ff => 4,
        LineBreak::Nel => 5,
        LineBreak::Ls => 6,
        LineBreak::Ps => 7,
    }
}

/// Text buffer (spec §4.1).
///
/// Uses `ropey::Rope`, because getting the index of a line start is O(log n) even for
/// 100MB-class files, and because it works on UTF-8 as is.
pub struct Document {
    rope: Rope,
    line_endings: LineEndingPolicy,
    /// Monotonically increases with each edit
    version: u64,
    undo: UndoStack,
}

impl Default for Document {
    fn default() -> Self {
        Self::new()
    }
}

impl Document {
    #[must_use]
    pub fn new() -> Document {
        Document {
            rope: Rope::new(),
            line_endings: LineEndingPolicy::Lf,
            version: 0,
            undo: UndoStack::new(),
        }
    }

    #[must_use]
    pub fn from_text(text: &str) -> Document {
        Document {
            rope: Rope::from_str(text),
            line_endings: LineEndingPolicy::detect(text),
            version: 0,
            undo: UndoStack::new(),
        }
    }

    /// Version that increases monotonically with each edit (spec §4.1).
    #[must_use]
    pub fn version(&self) -> u64 {
        self.version
    }

    #[must_use]
    pub fn line_endings(&self) -> LineEndingPolicy {
        self.line_endings
    }

    /// Identifier of the content. It has the same value when Undo / Redo returns to the same
    /// content.
    /// Unlike `version`, it can tell whether there are "changes" compared with the time of saving.
    #[must_use]
    pub fn undo_state(&self) -> u64 {
        self.undo.state_id()
    }

    /// Whether there is an edit to undo.
    #[must_use]
    pub fn can_undo(&self) -> bool {
        self.undo.can_undo()
    }

    /// Whether there is an undone edit to redo.
    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.undo.can_redo()
    }

    /// Makes the next input start a new Undo group (called on save).
    pub fn break_undo_group(&mut self) {
        self.undo.break_group();
    }

    /// Switches the line ending used for subsequent line break insertions. Does not change the text
    /// (conversion is done by the caller as an edit, so it can be undone).
    pub fn set_line_endings(&mut self, policy: LineEndingPolicy) {
        self.line_endings = policy;
    }

    /// Whether the mixed line endings warning should be shown (spec §4.3).
    #[must_use]
    pub fn has_mixed_line_endings(&self) -> bool {
        self.line_endings == LineEndingPolicy::Mixed
    }

    /// Number of logical lines. If the last line ends with a line break, the empty line after it
    /// also counts as one line.
    #[must_use]
    pub fn line_count(&self) -> u32 {
        u32::try_from(self.rope.len_lines()).unwrap_or(u32::MAX)
    }

    /// Returns the line's content as a "slice without the line break" (spec §4.3).
    ///
    /// Out-of-range line numbers return an empty slice.
    #[must_use]
    pub fn line(&self, line: LogicalLine) -> RopeSlice<'_> {
        let idx = line.0 as usize;
        if idx >= self.rope.len_lines() {
            return self
                .rope
                .slice(self.rope.len_chars()..self.rope.len_chars());
        }
        trim_line_break(self.rope.line(idx))
    }

    /// The line break terminating a logical line. `None` for the last line (one not ending in a
    /// line break).
    ///
    /// The recognized line breaks match `ropey`'s line splitting rules (E-16).
    #[must_use]
    pub fn line_break(&self, line: LogicalLine) -> Option<LineBreak> {
        let idx = line.0 as usize;
        if idx >= self.rope.len_lines() {
            return None;
        }
        line_break_of(self.rope.line(idx))
    }

    /// Number of chars in the whole Rope.
    #[must_use]
    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }

    /// Number of bytes in the whole Rope.
    #[must_use]
    pub fn len_bytes(&self) -> usize {
        self.rope.len_bytes()
    }

    /// Char index corresponding to the start of a logical line.
    #[must_use]
    pub fn line_to_char(&self, line: LogicalLine) -> CharIndex {
        let idx = (line.0 as usize).min(self.rope.len_lines().saturating_sub(1));
        CharIndex(self.rope.line_to_char(idx))
    }

    /// The logical line a char index belongs to.
    #[must_use]
    pub fn char_to_line(&self, ch: CharIndex) -> LogicalLine {
        let ch = ch.0.min(self.rope.len_chars());
        LogicalLine(u32::try_from(self.rope.char_to_line(ch)).unwrap_or(u32::MAX))
    }

    /// Edit. Deletes the chars in `range` and inserts `text` (spec §4.1).
    ///
    /// The timestamp uses the real time. When deterministic behavior is needed, such as in tests,
    /// use [`Document::edit_at`].
    pub fn edit(&mut self, range: Range<CharIndex>, text: &str) -> EditDelta {
        self.edit_at(range, text, now_ms())
    }

    /// Edit (with an explicit timestamp). Used only to decide Undo group boundaries (spec §4.4).
    pub fn edit_at(&mut self, range: Range<CharIndex>, text: &str, timestamp_ms: u64) -> EditDelta {
        let start = range.start.0.min(self.rope.len_chars());
        let end = range.end.0.min(self.rope.len_chars()).max(start);

        // Make only one copy of the deleted text for the Undo record and move it as is.
        // Previously a `String` was built and then `clone()`d, so a large replacement used
        // peak memory for two copies of the deleted text (E-20).
        let record = EditRecord {
            char_start: start,
            removed: slice_to_string(self.rope.slice(start..end)),
            inserted: text.to_owned(),
        };
        self.undo.push(record, timestamp_ms);

        self.apply_raw(start..end, text)
    }

    /// Undo. `None` if there is nothing to undo (spec §4.4).
    pub fn undo(&mut self) -> Option<EditDelta> {
        let group = self.undo.pop_undo()?;
        let mut merged: Option<EditDelta> = None;
        // Apply the edits in the group in reverse, newest first
        for rec in group.iter().rev() {
            let end = rec.char_start + rec.inserted.chars().count();
            let delta = self.apply_raw(rec.char_start..end, &rec.removed);
            merged = Some(match merged {
                Some(m) => m.merged(&delta),
                None => delta,
            });
        }
        self.undo.push_redo(group);
        merged
    }

    /// Redo. `None` if there is nothing to redo.
    pub fn redo(&mut self) -> Option<EditDelta> {
        let group = self.undo.pop_redo()?;
        let mut merged: Option<EditDelta> = None;
        for rec in group.iter() {
            let end = rec.char_start + rec.removed.chars().count();
            let delta = self.apply_raw(rec.char_start..end, &rec.inserted);
            merged = Some(match merged {
                Some(m) => m.merged(&delta),
                None => delta,
            });
        }
        self.undo.push_undo_group(group);
        merged
    }

    /// Actually applies the edit to the Rope and computes the `EditDelta`. Does not touch the
    /// Undo history.
    ///
    /// The line count change and dirty range are derived from the rope itself before and after
    /// the edit.
    /// Counting line breaks in the inserted/deleted strings separately is not used, because it
    /// disagrees with ropey's line count when a CRLF pair is split or joined at an edit boundary
    /// (e.g. inserting between `\r` and `\n`, or deleting only the `\n` of a CRLF) and breaks
    /// incremental layout.
    fn apply_raw(&mut self, range: Range<usize>, inserted: &str) -> EditDelta {
        let lines_before = self.rope.len_lines();

        if range.start < range.end {
            self.rope.remove(range.start..range.end);
        }
        if !inserted.is_empty() {
            self.rope.insert(range.start, inserted);
        }

        self.version += 1;

        let lines_after = self.rope.len_lines();
        let line_shift = i64::try_from(lines_after).unwrap_or(i64::MAX)
            - i64::try_from(lines_before).unwrap_or(0);

        // The dirty range is expressed in post-edit line numbers. From the line of the edit start
        // to the line at the end of the inserted text needs re-layout. Lines before the edit start
        // change neither in text nor in line break structure.
        let start_char = range.start.min(self.rope.len_chars());
        let end_char = range
            .start
            .saturating_add(inserted.chars().count())
            .min(self.rope.len_chars());
        let dirty_start = u32::try_from(self.rope.char_to_line(start_char)).unwrap_or(u32::MAX);
        let dirty_end = u32::try_from(self.rope.char_to_line(end_char))
            .unwrap_or(u32::MAX)
            .saturating_add(1);

        EditDelta {
            dirty_lines: LogicalLine(dirty_start)..LogicalLine(dirty_end.max(dirty_start + 1)),
            line_shift: i32::try_from(line_shift).unwrap_or(i32::MAX),
            new_version: self.version,
        }
    }
}

impl std::fmt::Display for Document {
    /// The whole buffer as a string (for tests / saving).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for chunk in self.rope.chunks() {
            f.write_str(chunk)?;
        }
        Ok(())
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Converts a Rope slice to a `String`. Allocates the required bytes at once and
/// copies it by iterating over chunks (no reallocation. E-20).
fn slice_to_string(slice: RopeSlice<'_>) -> String {
    let mut out = String::with_capacity(slice.len_bytes());
    for chunk in slice.chunks() {
        out.push_str(chunk);
    }
    out
}

/// The line break terminating a line. `None` for a line not ending in a line break.
fn line_break_of(line: RopeSlice<'_>) -> Option<LineBreak> {
    let len = line.len_chars();
    if len == 0 {
        return None;
    }
    let last = line.char(len - 1);
    if last == '\n' && len >= 2 && line.char(len - 2) == '\r' {
        return Some(LineBreak::Crlf);
    }
    LineBreak::of_char(last)
}

/// Returns the slice with the trailing line break (any kind of `LineBreak`) removed.
///
/// The recognized line breaks match `ropey`'s line splitting rules (E-16).
fn trim_line_break(line: RopeSlice<'_>) -> RopeSlice<'_> {
    match line_break_of(line) {
        Some(br) => line.slice(..line.len_chars() - br.len_chars()),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ci(i: usize) -> CharIndex {
        CharIndex(i)
    }

    #[test]
    fn detect_line_endings() {
        assert_eq!(LineEndingPolicy::detect("a\nb\n"), LineEndingPolicy::Lf);
        assert_eq!(
            LineEndingPolicy::detect("a\r\nb\r\n"),
            LineEndingPolicy::Crlf
        );
        assert_eq!(LineEndingPolicy::detect("a\rb\r"), LineEndingPolicy::Cr);
        assert_eq!(
            LineEndingPolicy::detect("a\r\nb\n"),
            LineEndingPolicy::Mixed
        );
        assert_eq!(LineEndingPolicy::detect("abc"), LineEndingPolicy::Lf);
    }

    /// E-16: Unicode line breaks are also detected as a kind of line break.
    #[test]
    fn detect_unicode_line_endings() {
        assert_eq!(LineEndingPolicy::detect("a\u{0B}b"), LineEndingPolicy::Vt);
        assert_eq!(LineEndingPolicy::detect("a\u{0C}b"), LineEndingPolicy::Ff);
        assert_eq!(LineEndingPolicy::detect("a\u{85}b"), LineEndingPolicy::Nel);
        assert_eq!(LineEndingPolicy::detect("a\u{2028}b"), LineEndingPolicy::Ls);
        assert_eq!(LineEndingPolicy::detect("a\u{2029}b"), LineEndingPolicy::Ps);
    }

    /// E-16: Unicode line breaks coexisting with LF trigger the mixed warning (none are missed).
    #[test]
    fn unicode_break_mixed_with_lf_is_reported() {
        for other in ["\u{0B}", "\u{0C}", "\u{85}", "\u{2028}", "\u{2029}"] {
            let text = format!("a\nb{other}c\n");
            assert_eq!(
                LineEndingPolicy::detect(&text),
                LineEndingPolicy::Mixed,
                "mix of {other:?} and LF is not detected"
            );
            assert!(Document::from_text(&text).has_mixed_line_endings());
        }
    }

    /// E-16 completion condition: line break detection matches ropey's line splitting.
    #[test]
    fn line_break_detection_matches_rope_line_split() {
        let texts = [
            "a\nb\r\nc\rd\u{0B}e\u{0C}f\u{85}g\u{2028}h\u{2029}i",
            "\r\n\r\n",
            "\r\u{85}\r\n",
            "no breaks at all",
            "trailing\n",
            "Â\u{2027}\u{2600}mixed\u{85}bytes\n",
            "",
        ];
        for text in texts {
            let doc = Document::from_text(text);
            let breaks: Vec<(usize, LineBreak)> = crate::line_breaks(text).collect();

            // Line count = line break count + 1
            assert_eq!(
                doc.line_count() as usize,
                breaks.len() + 1,
                "line count does not match line break count: {text:?}"
            );

            // Each line's content matches the text split at the line breaks
            let mut prev = 0usize;
            for (i, (at, br)) in breaks.iter().enumerate() {
                assert_eq!(
                    doc.line(LogicalLine(u32::try_from(i).unwrap())).to_string(),
                    &text[prev..*at],
                    "content of line {i} does not match: {text:?}"
                );
                assert_eq!(
                    doc.line_break(LogicalLine(u32::try_from(i).unwrap())),
                    Some(*br)
                );
                prev = at + br.len_utf8();
            }
            let last = u32::try_from(breaks.len()).unwrap();
            assert_eq!(doc.line(LogicalLine(last)).to_string(), &text[prev..]);
            assert_eq!(doc.line_break(LogicalLine(last)), None);
        }
    }

    #[test]
    fn insert_text_round_trips_policy() {
        for text in [
            "a\nb",
            "a\r\nb",
            "a\rb",
            "a\u{0B}b",
            "a\u{0C}b",
            "a\u{85}b",
            "a\u{2028}b",
            "a\u{2029}b",
        ] {
            let policy = LineEndingPolicy::detect(text);
            assert_eq!(LineEndingPolicy::detect(policy.insert_text()), policy);
        }
        // Mixed returns LF because of the no-automatic-unification policy
        assert_eq!(LineEndingPolicy::Mixed.insert_text(), "\n");
    }

    /// The order of `break_index` and `ALL_LINE_BREAKS` has not drifted apart.
    #[test]
    fn break_index_matches_table() {
        for (i, br) in ALL_LINE_BREAKS.iter().enumerate() {
            assert_eq!(break_index(*br), i);
        }
    }

    #[test]
    fn line_returns_slice_without_break() {
        let doc = Document::from_text("hello\r\nworld\nlast");
        assert_eq!(doc.line(LogicalLine(0)).to_string(), "hello");
        assert_eq!(doc.line(LogicalLine(1)).to_string(), "world");
        assert_eq!(doc.line(LogicalLine(2)).to_string(), "last");
        assert_eq!(doc.line(LogicalLine(99)).to_string(), "");
    }

    #[test]
    fn edit_returns_delta_and_bumps_version() {
        let mut doc = Document::from_text("aaa\nbbb\nccc\n");
        assert_eq!(doc.version(), 0);
        let d = doc.edit_at(ci(4)..ci(4), "X", 0);
        assert_eq!(doc.to_string(), "aaa\nXbbb\nccc\n");
        assert_eq!(d.dirty_lines, LogicalLine(1)..LogicalLine(2));
        assert_eq!(d.line_shift, 0);
        assert_eq!(d.new_version, 1);
    }

    #[test]
    fn edit_insert_newline_shifts_lines() {
        let mut doc = Document::from_text("aaa\nbbb\n");
        let d = doc.edit_at(ci(1)..ci(1), "X\nY", 0);
        assert_eq!(doc.to_string(), "aX\nYaa\nbbb\n");
        assert_eq!(d.line_shift, 1);
        assert_eq!(d.dirty_lines, LogicalLine(0)..LogicalLine(2));
    }

    #[test]
    fn edit_delete_across_lines() {
        let mut doc = Document::from_text("aaa\nbbb\nccc\n");
        // Delete "a[aa\nbb]b" → lines joined
        let d = doc.edit_at(ci(1)..ci(6), "", 0);
        assert_eq!(doc.to_string(), "ab\nccc\n");
        assert_eq!(d.line_shift, -1);
        assert_eq!(d.dirty_lines, LogicalLine(0)..LogicalLine(1));
    }

    #[test]
    fn undo_redo_roundtrip() {
        let mut doc = Document::from_text("hello\n");
        doc.edit_at(ci(5)..ci(5), " world", 0);
        assert_eq!(doc.to_string(), "hello world\n");
        let d = doc.undo().expect("undo");
        assert_eq!(doc.to_string(), "hello\n");
        assert!(d.new_version > 1);
        doc.redo().expect("redo");
        assert_eq!(doc.to_string(), "hello world\n");
        assert!(doc.undo().is_some());
        assert!(doc.undo().is_none());
    }

    #[test]
    fn undo_groups_rapid_char_input() {
        let mut doc = Document::new();
        // Consecutive single-char input within 500ms is one group (spec §4.4)
        doc.edit_at(ci(0)..ci(0), "a", 0);
        doc.edit_at(ci(1)..ci(1), "b", 100);
        doc.edit_at(ci(2)..ci(2), "c", 200);
        assert_eq!(doc.to_string(), "abc");
        doc.undo().expect("undo");
        assert_eq!(doc.to_string(), "");
    }

    #[test]
    fn undo_splits_on_time_gap() {
        let mut doc = Document::new();
        doc.edit_at(ci(0)..ci(0), "a", 0);
        doc.edit_at(ci(1)..ci(1), "b", 1000); // over 500ms → new group
        doc.undo().expect("undo");
        assert_eq!(doc.to_string(), "a");
        doc.undo().expect("undo");
        assert_eq!(doc.to_string(), "");
    }

    #[test]
    fn undo_splits_on_non_char_input() {
        let mut doc = Document::from_text("abcdef");
        doc.edit_at(ci(6)..ci(6), "g", 0);
        // A deletion (non-character input) is a boundary
        doc.edit_at(ci(0)..ci(2), "", 10);
        assert_eq!(doc.to_string(), "cdefg");
        doc.undo().expect("undo");
        assert_eq!(doc.to_string(), "abcdefg");
        doc.undo().expect("undo");
        assert_eq!(doc.to_string(), "abcdef");
    }

    #[test]
    fn mixed_endings_preserved() {
        let mut doc = Document::from_text("a\r\nb\nc\r");
        assert!(doc.has_mixed_line_endings());
        doc.edit_at(ci(0)..ci(0), "X", 0);
        // No automatic unification (spec §4.3)
        assert_eq!(doc.to_string(), "Xa\r\nb\nc\r");
    }

    #[test]
    fn multibyte_edit() {
        let mut doc = Document::from_text("こんにちは\n");
        let d = doc.edit_at(ci(2)..ci(4), "ばん", 0);
        assert_eq!(doc.to_string(), "こんばんは\n");
        assert_eq!(d.line_shift, 0);
        doc.undo().expect("undo");
        assert_eq!(doc.to_string(), "こんにちは\n");
    }
}
