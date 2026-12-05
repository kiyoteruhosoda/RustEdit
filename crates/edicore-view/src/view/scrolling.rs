//! Scrolling, hit testing and converting between positions.

use super::*;

impl EditorView {
    // ---- Scrolling ---------------------------------------------------------

    pub(super) fn scroll_lines(&mut self, delta: i32) -> CommandOutcome {
        let target = i64::from(self.viewport.scroll_row) + i64::from(delta);
        self.scroll_to_row(u32::try_from(target.max(0)).unwrap_or(0))
    }

    /// Scrolls to the given display row. Pushes the shift plan onto the invalidated regions (E-6).
    pub fn scroll_to_row(&mut self, row: u32) -> CommandOutcome {
        let row_count = self.snapshot.row_count();
        let max = row_count.saturating_sub(self.viewport.visible_row_capacity().max(1));
        let row = row.min(max);
        if row == self.viewport.scroll_row {
            return CommandOutcome::default();
        }
        let plan = self.viewport.plan_scroll_to_row(row, row_count);
        self.viewport.scroll_row = row;
        self.invalidation.push_scroll(&plan);
        CommandOutcome {
            scrolled: true,
            ..CommandOutcome::default()
        }
    }

    /// Scrolls so the caret is within the visible range.
    pub fn scroll_to_caret(&mut self) -> CommandOutcome {
        let pos = self.caret_layout_pos();
        let capacity = self.viewport.visible_row_capacity().max(1);
        let top = self.viewport.scroll_row;
        let mut outcome = CommandOutcome::default();

        if pos.row.0 < top {
            outcome = outcome.merged(self.scroll_to_row(pos.row.0));
        } else if pos.row.0 >= top + capacity {
            outcome = outcome.merged(self.scroll_to_row(pos.row.0 + 1 - capacity));
        }

        // Horizontal scroll (not done while wrapping)
        if !self.engine.config().is_wrapped() {
            let cols = self.viewport.visible_column_capacity().max(1);
            let left = self.viewport.scroll_col;
            let new_col = if pos.col.0 < left {
                Some(pos.col.0)
            } else if pos.col.0 >= left + cols {
                Some(pos.col.0 + 1 - cols)
            } else {
                None
            };
            if let Some(c) = new_col {
                self.viewport.scroll_col = c;
                self.invalidate(Invalidation::Region(RegionKind::TextArea));
                self.invalidate(Invalidation::Region(RegionKind::Ruler));
                outcome.scrolled = true;
            }
        }
        outcome
    }

    pub(super) fn clamp_scroll(&mut self) {
        let max_row = self
            .snapshot
            .row_count()
            .saturating_sub(self.viewport.visible_row_capacity().max(1));
        self.viewport.scroll_row = self.viewport.scroll_row.min(max_row);
    }

    // ---- Position utilities ------------------------------------------------

    /// Client coordinates -> logical position.
    #[must_use]
    pub fn hit_test(&self, at: ClientPos) -> LogicalPos {
        self.snapshot
            .to_logical(self.viewport.hit_test(at, &self.snapshot))
    }

    pub(super) fn set_primary(&mut self, caret: Caret) {
        if self.carets.is_empty() {
            self.carets.push(caret);
        } else {
            self.carets[0] = caret;
        }
    }

    pub(super) fn invalidate_caret_row(&mut self) {
        let row = self.caret_layout_pos().row;
        self.invalidate(Invalidation::Rows(row..LayoutRow(row.0 + 1)));
    }

    pub(super) fn clamp_pos(&self, pos: LogicalPos) -> LogicalPos {
        let line = LogicalLine(pos.line.0.min(self.doc.line_count().saturating_sub(1)));
        let text: String = self.doc.line(line).into();
        let mut byte = (pos.byte.0 as usize).min(text.len());
        while byte > 0 && !text.is_char_boundary(byte) {
            byte -= 1;
        }
        // E-21 / E-22: keep the caret somewhere that actually has a display
        // row — before a line's truncation point, and out of folded ranges.
        self.snapshot.clamp_logical(LogicalPos {
            line,
            byte: ByteOffset(u32::try_from(byte).unwrap_or(0)),
        })
    }

    pub(super) fn prev_grapheme(&self, pos: LogicalPos) -> LogicalPos {
        if pos.byte.0 == 0 {
            if pos.line.0 == 0 {
                return pos;
            }
            let prev = LogicalLine(pos.line.0 - 1);
            return self.line_end(prev);
        }
        // At a wrap boundary, resolve as "the end of the previous display row". Looking it up
        // as Downstream gives the start of the wrapped row (in-row byte 0), so the previous
        // grapheme cannot be found and the caret would not move.
        let layout = self
            .snapshot
            .to_layout_with_affinity(pos, Affinity::Upstream);
        let Some(row) = self.snapshot.row(layout.row) else {
            return pos;
        };
        // Find the grapheme boundary just before the in-row byte position
        let in_row = pos.byte.0.saturating_sub(row.start_byte.0) as usize;
        let mut b = 0usize;
        let mut prev = 0usize;
        while b < in_row {
            prev = b;
            b = row.next_grapheme_boundary(b);
            if b <= prev {
                break;
            }
        }
        LogicalPos {
            line: pos.line,
            byte: ByteOffset(row.start_byte.0 + u32::try_from(prev).unwrap_or(0)),
        }
    }

    pub(super) fn next_grapheme(&self, pos: LogicalPos) -> LogicalPos {
        let text: String = self.doc.line(pos.line).into();
        // E-21: treat the truncation point as the end of the line so
        // right-arrow moves on to the next line instead of walking into
        // bytes that are never drawn.
        let limit = self
            .snapshot
            .line_truncated_at(pos.line)
            .map(|at| at as usize)
            .unwrap_or(text.len())
            .min(text.len());
        let text = text[..limit].to_string();
        let byte = (pos.byte.0 as usize).min(text.len());
        if byte >= text.len() {
            if pos.line.0 + 1 >= self.doc.line_count() {
                return pos;
            }
            return LogicalPos {
                line: LogicalLine(pos.line.0 + 1),
                byte: ByteOffset(0),
            };
        }
        let layout = self.snapshot.to_layout(pos);
        let Some(row) = self.snapshot.row(layout.row) else {
            return pos;
        };
        let in_row = byte.saturating_sub(row.start_byte.0 as usize);
        let next = row.next_grapheme_boundary(in_row);
        LogicalPos {
            line: pos.line,
            byte: ByteOffset(row.start_byte.0 + u32::try_from(next).unwrap_or(0)),
        }
    }

    pub(super) fn word_left(&self, pos: LogicalPos) -> LogicalPos {
        let text: String = self.doc.line(pos.line).into();
        if pos.byte.0 == 0 {
            return self.prev_grapheme(pos);
        }
        let b = prev_word_boundary(&text, pos.byte.0 as usize);
        LogicalPos {
            line: pos.line,
            byte: ByteOffset(u32::try_from(b).unwrap_or(0)),
        }
    }

    pub(super) fn word_right(&self, pos: LogicalPos) -> LogicalPos {
        let text: String = self.doc.line(pos.line).into();
        if pos.byte.0 as usize >= text.len() {
            return self.next_grapheme(pos);
        }
        let b = next_word_boundary(&text, pos.byte.0 as usize);
        LogicalPos {
            line: pos.line,
            byte: ByteOffset(u32::try_from(b).unwrap_or(0)),
        }
    }

    pub(super) fn to_char_index(&self, pos: LogicalPos) -> CharIndex {
        let line_start = self.doc.line_to_char(pos.line).0;
        let text: String = self.doc.line(pos.line).into();
        let mut byte = (pos.byte.0 as usize).min(text.len());
        while byte > 0 && !text.is_char_boundary(byte) {
            byte -= 1;
        }
        CharIndex(line_start + text[..byte].chars().count())
    }

    pub(super) fn pos_of_char_index(&self, ch: CharIndex) -> LogicalPos {
        let ch = CharIndex(ch.0.min(self.doc.len_chars()));
        let line = self.doc.char_to_line(ch);
        let line_start = self.doc.line_to_char(line).0;
        let text: String = self.doc.line(line).into();
        let chars_in = ch.0.saturating_sub(line_start);
        let byte = text
            .char_indices()
            .nth(chars_in)
            .map_or(text.len(), |(b, _)| b);
        LogicalPos {
            line,
            byte: ByteOffset(u32::try_from(byte).unwrap_or(0)),
        }
    }

    pub(super) fn text_between(&self, start: LogicalPos, end: LogicalPos) -> String {
        let (start, end) = pos_min_max(start, end);
        debug_assert!(pos_le(start, end));
        let a = self.to_char_index(start);
        let b = self.to_char_index(end);
        self.doc
            .to_string()
            .chars()
            .skip(a.0)
            .take(b.0.saturating_sub(a.0))
            .collect()
    }
}
