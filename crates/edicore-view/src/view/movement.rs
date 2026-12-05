//! Moving the caret and selecting.

use super::*;

impl EditorView {
    // ---- Caret movement ----------------------------------------------------

    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub(super) fn move_caret(&mut self, motion: Motion, select: bool) -> CommandOutcome {
        let mut caret = self.caret();
        let had_selection = caret.has_selection();
        if select {
            caret.begin_selection();
        } else if let Some((start, end)) = caret.selection() {
            // When clearing a selection, left/right moves snap to the selection edge
            match motion {
                Motion::CharLeft | Motion::WordLeft => {
                    caret.pos = start;
                    caret.clear_selection();
                    caret.goal_col = None;
                    self.set_primary(caret);
                    self.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
                    return CommandOutcome {
                        caret_moved: true,
                        selection_changed: true,
                        ..CommandOutcome::default()
                    };
                }
                Motion::CharRight | Motion::WordRight => {
                    caret.pos = end;
                    caret.clear_selection();
                    caret.goal_col = None;
                    self.set_primary(caret);
                    self.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
                    return CommandOutcome {
                        caret_moved: true,
                        selection_changed: true,
                        ..CommandOutcome::default()
                    };
                }
                _ => caret.clear_selection(),
            }
        }

        let vertical = matches!(
            motion,
            Motion::LineUp | Motion::LineDown | Motion::PageUp | Motion::PageDown
        );
        let before = caret.pos;

        match motion {
            Motion::CharLeft => caret.pos = self.prev_grapheme(caret.pos),
            Motion::CharRight => caret.pos = self.next_grapheme(caret.pos),
            Motion::WordLeft => caret.pos = self.word_left(caret.pos),
            Motion::WordRight => caret.pos = self.word_right(caret.pos),
            Motion::RowStart => caret.pos = self.row_edge(caret, false),
            Motion::RowEnd => caret.pos = self.row_edge(caret, true),
            Motion::LineStart => caret.pos = self.line_start_smart(caret.pos),
            Motion::LineEnd => caret.pos = self.line_end(caret.pos.line),
            Motion::DocStart => {
                caret.pos = LogicalPos {
                    line: LogicalLine(0),
                    byte: ByteOffset(0),
                };
            }
            Motion::DocEnd => {
                let last = LogicalLine(self.doc.line_count().saturating_sub(1));
                caret.pos = self.line_end(last);
            }
            Motion::LineUp => caret = self.move_rows(caret, -1),
            Motion::LineDown => caret = self.move_rows(caret, 1),
            Motion::PageUp => {
                let n = i64::from(self.viewport.visible_row_capacity()).max(1);
                caret = self.move_rows(caret, -n);
            }
            Motion::PageDown => {
                let n = i64::from(self.viewport.visible_row_capacity()).max(1);
                caret = self.move_rows(caret, n);
            }
        }

        if !vertical {
            caret.goal_col = None;
        }
        // Affinity at a wrap boundary: when moving to end of line, stay at the previous row's end
        caret.affinity = match motion {
            Motion::RowEnd | Motion::LineEnd => Affinity::Upstream,
            _ => Affinity::Downstream,
        };
        let moved = caret.pos != before;
        self.set_primary(caret);
        if moved || had_selection != caret.has_selection() {
            self.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
        }
        CommandOutcome {
            caret_moved: moved,
            selection_changed: had_selection != caret.has_selection() || (select && moved),
            ..CommandOutcome::default()
        }
    }

    /// Moves up / down by `delta` display rows, keeping the goal column (spec §3.3).
    /// Down on the last row goes to the end of the document, Up on the first to its start.
    pub(super) fn move_rows(&self, mut caret: Caret, delta: i64) -> Caret {
        let cur = caret.layout_pos(&self.snapshot);
        let goal = caret.goal_col.unwrap_or(cur.col);
        let max_row = i64::from(self.snapshot.row_count().saturating_sub(1));
        let target_row = (i64::from(cur.row.0) + delta).clamp(0, max_row);
        // Moving down from the last row (or up from the first) has nowhere to go, so go
        // to the end (or start) of the document instead, like VS Code. The goal column
        // stays for the way back.
        if delta > 0 && i64::from(cur.row.0) >= max_row {
            let last = LogicalLine(self.doc.line_count().saturating_sub(1));
            caret.pos = self.line_end(last);
            caret.goal_col = Some(goal);
            return caret;
        }
        if delta < 0 && cur.row.0 == 0 {
            caret.pos = LogicalPos {
                line: LogicalLine(0),
                byte: ByteOffset(0),
            };
            caret.goal_col = Some(goal);
            return caret;
        }
        let target = LayoutPos {
            row: LayoutRow(u32::try_from(target_row).unwrap_or(0)),
            col: goal,
        };
        caret.pos = self.snapshot.to_logical(target);
        caret.goal_col = Some(goal);
        caret
    }

    /// Start / end of the display row (wrap unit).
    pub(super) fn row_edge(&self, caret: Caret, end: bool) -> LogicalPos {
        let cur = caret.layout_pos(&self.snapshot);
        let Some(row) = self.snapshot.row(cur.row) else {
            return caret.pos;
        };
        let col = if end {
            Column(row.width_cols)
        } else {
            Column(0)
        };
        self.snapshot.to_logical(LayoutPos { row: cur.row, col })
    }

    /// Start of the logical line. Toggles between just after the indent and line start.
    pub(super) fn line_start_smart(&self, pos: LogicalPos) -> LogicalPos {
        let text: String = self.doc.line(pos.line).into();
        let indent = text
            .find(|c: char| !c.is_whitespace())
            .unwrap_or(text.len());
        let indent = u32::try_from(indent).unwrap_or(0);
        LogicalPos {
            line: pos.line,
            byte: ByteOffset(if pos.byte.0 == indent { 0 } else { indent }),
        }
    }

    /// Logical position of the end of the line.
    ///
    /// E-21: on a line where drawing was truncated, the "end of line" is the truncation
    /// point, not the end in the document. Nothing after it belongs to any display row, so
    /// if the End key or a click could reach it, the caret would vanish from the screen.
    pub(super) fn line_end(&self, line: LogicalLine) -> LogicalPos {
        let len = self.doc.line(line).len_bytes();
        let byte = u32::try_from(len).unwrap_or(0);
        let limit = self.snapshot.line_truncated_at(line).unwrap_or(byte);
        LogicalPos {
            line,
            byte: ByteOffset(byte.min(limit)),
        }
    }

    pub(super) fn set_caret_logical(&mut self, pos: LogicalPos, select: bool) -> CommandOutcome {
        let mut caret = self.caret();
        let before = caret.pos;
        let had_selection = caret.has_selection();
        if select {
            caret.begin_selection();
        } else {
            caret.clear_selection();
        }
        caret.pos = self.clamp_pos(pos);
        caret.goal_col = None;
        caret.affinity = Affinity::Downstream;
        self.set_primary(caret);
        self.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
        CommandOutcome {
            caret_moved: caret.pos != before,
            selection_changed: had_selection != caret.has_selection() || select,
            ..CommandOutcome::default()
        }
    }

    pub(super) fn select_all(&mut self) -> CommandOutcome {
        let last = LogicalLine(self.doc.line_count().saturating_sub(1));
        let mut caret = Caret::at(self.line_end(last));
        caret.anchor = Some(LogicalPos {
            line: LogicalLine(0),
            byte: ByteOffset(0),
        });
        self.set_primary(caret);
        self.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
        CommandOutcome {
            caret_moved: true,
            selection_changed: true,
            ..CommandOutcome::default()
        }
    }

    pub(super) fn select_word_at(&mut self, at: ClientPos) -> CommandOutcome {
        let pos = self.hit_test(at);
        let text: String = self.doc.line(pos.line).into();
        let (start, end) = word_range_at(&text, pos.byte.0 as usize);
        let mut caret = Caret::at(LogicalPos {
            line: pos.line,
            byte: ByteOffset(u32::try_from(end).unwrap_or(0)),
        });
        caret.anchor = Some(LogicalPos {
            line: pos.line,
            byte: ByteOffset(u32::try_from(start).unwrap_or(0)),
        });
        self.set_primary(caret);
        self.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
        CommandOutcome {
            caret_moved: true,
            selection_changed: true,
            ..CommandOutcome::default()
        }
    }

    pub(super) fn select_line_at(&mut self, at: ClientPos) -> CommandOutcome {
        let pos = self.hit_test(at);
        self.select_lines(pos.line, pos.line)
    }

    /// Whether `at` is on the line numbers (the gutter left of the text).
    pub(super) fn on_line_numbers(&self, at: ClientPos) -> bool {
        let gutter = self.viewport.gutter_rect();
        gutter.w > 0 && at.x >= gutter.x && at.x < gutter.x + gutter.w && at.y >= gutter.y
    }

    /// A click on a line number selects that whole line (VS Code style); with Shift it
    /// extends the selection by whole lines. Dragging from there keeps selecting lines.
    pub(super) fn click_line_number(&mut self, at: ClientPos, extend: bool) -> CommandOutcome {
        let line = self.hit_test(at).line;
        let from = if extend {
            self.line_drag.unwrap_or_else(|| {
                let caret = self.caret();
                caret.anchor.unwrap_or(caret.pos).line
            })
        } else {
            line
        };
        self.line_drag = Some(from);
        self.select_lines(from, line)
    }

    /// Selects lines `from` through `to`, whole and with their line breaks. The caret goes
    /// to the `to` end, so dragging upward leaves it at the top.
    pub(super) fn select_lines(&mut self, from: LogicalLine, to: LogicalLine) -> CommandOutcome {
        let (top, _) = self.whole_line(from.min(to));
        let (_, bottom) = self.whole_line(from.max(to));
        let mut caret = if to < from {
            Caret::at(top)
        } else {
            Caret::at(bottom)
        };
        caret.anchor = Some(if to < from { bottom } else { top });
        self.set_primary(caret);
        self.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
        CommandOutcome {
            caret_moved: true,
            selection_changed: true,
            ..CommandOutcome::default()
        }
    }
}
