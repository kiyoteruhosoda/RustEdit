//! Editing: commands, inserting, indenting, deleting, undo and the clipboard.

use super::*;

impl EditorView {
    /// Applies a command (spec §12 M4/M5).
    pub fn apply(
        &mut self,
        command: &ViewCommand,
        clipboard: &mut dyn Clipboard,
    ) -> Result<CommandOutcome, ViewError> {
        let outcome = match command {
            ViewCommand::InsertText(text) => self.insert_text(text),
            ViewCommand::InsertNewline => {
                let nl = self.doc.line_endings().insert_text();
                self.insert_text(nl)
            }
            ViewCommand::InsertTab => self.indent("\t"),
            ViewCommand::Indent(text) => self.indent(text),
            ViewCommand::Unindent(chars) => self.unindent(chars),
            ViewCommand::Delete(unit) => self.delete(*unit),
            ViewCommand::Move { motion, select } => self.move_caret(*motion, *select),
            ViewCommand::ClickAt { at, select } => {
                if self.on_line_numbers(*at) {
                    self.click_line_number(*at, *select)
                } else {
                    self.line_drag = None;
                    let pos = self.hit_test(*at);
                    self.set_caret_logical(pos, *select)
                }
            }
            ViewCommand::DragTo { at } => {
                let pos = self.hit_test(*at);
                match self.line_drag {
                    Some(from) => self.select_lines(from, pos.line),
                    None => self.set_caret_logical(pos, true),
                }
            }
            ViewCommand::GoToLayoutPos { at, select } => {
                let pos = self.snapshot.to_logical(*at);
                self.set_caret_logical(pos, *select)
            }
            ViewCommand::SelectAll => self.select_all(),
            ViewCommand::SelectWordAt { at } => self.select_word_at(*at),
            ViewCommand::SelectLineAt { at } => self.select_line_at(*at),
            ViewCommand::Undo => self.undo(),
            ViewCommand::Redo => self.redo(),
            ViewCommand::Copy => self.copy(clipboard)?,
            ViewCommand::Cut => self.cut(clipboard)?,
            ViewCommand::Paste => self.paste(clipboard)?,
            ViewCommand::ToggleOverwrite => {
                self.overwrite = !self.overwrite;
                self.invalidate_caret_row();
                CommandOutcome {
                    caret_moved: true,
                    ..CommandOutcome::default()
                }
            }
            ViewCommand::ScrollLines(delta) => self.scroll_lines(*delta),
            ViewCommand::ScrollToCaret => self.scroll_to_caret(),
        };
        // After an edit or caret move, bring the caret into the visible range
        let outcome = if outcome.edited || outcome.caret_moved {
            outcome.merged(self.scroll_to_caret())
        } else {
            outcome
        };
        Ok(outcome)
    }

    // ---- Editing -----------------------------------------------------------

    pub(super) fn insert_text(&mut self, text: &str) -> CommandOutcome {
        if text.is_empty() {
            return CommandOutcome::default();
        }
        let caret = self.caret();
        let (start, end) = match caret.selection() {
            Some(sel) => sel,
            None if self.overwrite => {
                // Overwrite mode: replace the following grapheme cluster.
                // At end of line it would wrap onto the next line, so fall back to inserting so
                // the newline is not eaten
                let next = self.next_grapheme(caret.pos);
                if next.line == caret.pos.line {
                    (caret.pos, next)
                } else {
                    (caret.pos, caret.pos)
                }
            }
            None => (caret.pos, caret.pos),
        };
        self.replace_range(start, end, text);
        CommandOutcome {
            edited: true,
            caret_moved: true,
            selection_changed: caret.has_selection(),
            ..CommandOutcome::default()
        }
    }

    /// Whether the selection is a block of whole lines that a typed space or Tab indents:
    /// it covers more than one line (a selection ending at the very start of a line does not
    /// count that line), or all of one line, as a click on its line number selects it.
    #[must_use]
    pub fn selection_spans_lines(&self) -> bool {
        self.line_block().is_some()
    }

    /// The lines [`Self::selection_spans_lines`] is about, first and last.
    pub(super) fn line_block(&self) -> Option<(LogicalLine, LogicalLine)> {
        let (first, last) = self.selected_lines()?;
        if first != last {
            return Some((first, last));
        }
        // One line: the selection must run from its start to its end (the line break may be
        // in it or not), and hold something.
        let (start, end) = self.selection()?;
        let len = self.doc.line(first).len_bytes();
        let whole =
            start.byte.0 == 0 && (end.line != first || end.byte.0 as usize == len) && start != end;
        whole.then_some((first, last))
    }

    /// First and last line the selection touches. A selection ending at the start of a later
    /// line leaves that line out, as when whole lines are selected by dragging down.
    pub(super) fn selected_lines(&self) -> Option<(LogicalLine, LogicalLine)> {
        let (start, end) = self.selection()?;
        let last = if end.byte.0 == 0 && end.line.0 > start.line.0 {
            LogicalLine(end.line.0 - 1)
        } else {
            end.line
        };
        Some((start.line, last))
    }

    pub(super) fn indent(&mut self, text: &str) -> CommandOutcome {
        match self.line_block() {
            Some((first, last)) if !text.is_empty() => {
                self.edit_lines(first, last, |line| Some(format!("{text}{line}")))
            }
            _ => self.insert_text(text),
        }
    }

    pub(super) fn unindent(&mut self, chars: &str) -> CommandOutcome {
        let (first, last) = self
            .selected_lines()
            .unwrap_or((self.caret().pos.line, self.caret().pos.line));
        self.edit_lines(first, last, |line| {
            let c = line.chars().next().filter(|c| chars.contains(*c))?;
            Some(line[c.len_utf8()..].to_string())
        })
    }

    /// Rewrites lines `first..=last` through `f` (`None` keeps a line) as one edit, so one Undo
    /// reverts it. Line breaks stay as they are. Afterwards the lines are selected, keeping
    /// the caret on the side it was on.
    pub(super) fn edit_lines(
        &mut self,
        first: LogicalLine,
        last: LogicalLine,
        f: impl Fn(&str) -> Option<String>,
    ) -> CommandOutcome {
        let caret = self.caret();
        let mut changed = false;
        let mut text = String::new();
        for n in first.0..=last.0 {
            let line: String = self.doc.line(LogicalLine(n)).into();
            match f(&line) {
                Some(new) => {
                    changed |= new != line;
                    text.push_str(&new);
                }
                None => text.push_str(&line),
            }
            if n < last.0 {
                if let Some(br) = self.doc.line_break(LogicalLine(n)) {
                    text.push_str(br.as_str());
                }
            }
        }
        if !changed {
            return CommandOutcome::default();
        }
        let start = LogicalPos {
            line: first,
            byte: ByteOffset(0),
        };
        let old_len = self.doc.line(last).len_bytes();
        let old_end = LogicalPos {
            line: last,
            byte: ByteOffset(u32::try_from(old_len).unwrap_or(u32::MAX)),
        };
        self.replace_range(start, old_end, &text);

        // Keep a selection that ended at the start of the next line ending there.
        let end = match caret.selection() {
            Some((_, end)) if end.line.0 > last.0 => end,
            _ => {
                let len = self.doc.line(last).len_bytes();
                LogicalPos {
                    line: last,
                    byte: ByteOffset(u32::try_from(len).unwrap_or(u32::MAX)),
                }
            }
        };
        let caret_first =
            caret.anchor.is_some_and(|anchor| pos_le(caret.pos, anchor)) && caret.has_selection();
        let mut selection = Caret::at(if caret_first { start } else { end });
        selection.anchor = Some(if caret_first { end } else { start });
        if !caret.has_selection() {
            // Unindenting the caret's line: keep the caret where it was in the text.
            let removed = old_len.saturating_sub(self.doc.line(last).len_bytes());
            let byte = (caret.pos.byte.0 as usize).saturating_sub(removed);
            selection = Caret::at(self.clamp_pos(LogicalPos {
                line: caret.pos.line,
                byte: ByteOffset(u32::try_from(byte).unwrap_or(0)),
            }));
        }
        self.set_primary(selection);
        self.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
        CommandOutcome {
            edited: true,
            caret_moved: true,
            selection_changed: caret.has_selection(),
            ..CommandOutcome::default()
        }
    }

    pub(super) fn delete(&mut self, unit: DeleteUnit) -> CommandOutcome {
        let caret = self.caret();
        let (start, end) = if let Some(sel) = caret.selection() {
            sel
        } else {
            match unit {
                DeleteUnit::PrevChar => (self.prev_grapheme(caret.pos), caret.pos),
                DeleteUnit::NextChar => (caret.pos, self.next_grapheme(caret.pos)),
                DeleteUnit::PrevWord => (self.word_left(caret.pos), caret.pos),
                DeleteUnit::NextWord => (caret.pos, self.word_right(caret.pos)),
                DeleteUnit::ToLineEnd => (caret.pos, self.line_end(caret.pos.line)),
                DeleteUnit::Line => {
                    let start = LogicalPos {
                        line: caret.pos.line,
                        byte: ByteOffset(0),
                    };
                    let end = if caret.pos.line.0 + 1 < self.doc.line_count() {
                        LogicalPos {
                            line: LogicalLine(caret.pos.line.0 + 1),
                            byte: ByteOffset(0),
                        }
                    } else {
                        self.line_end(caret.pos.line)
                    };
                    (start, end)
                }
            }
        };
        if start == end {
            return CommandOutcome::default();
        }
        self.replace_range(start, end, "");
        CommandOutcome {
            edited: true,
            caret_moved: true,
            selection_changed: caret.has_selection(),
            ..CommandOutcome::default()
        }
    }

    /// Replaces a logical range and updates the layout and caret.
    /// Leaves the range selected and scrolls so the caret is visible.
    /// The entry point for operations that select a known location, such as search.
    pub fn select_range(&mut self, start: LogicalPos, end: LogicalPos) -> CommandOutcome {
        let start = self.clamp_pos(start);
        let end = self.clamp_pos(end);
        let mut caret = Caret::at(end);
        caret.anchor = Some(start);
        self.set_primary(caret);
        self.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
        let outcome = CommandOutcome {
            caret_moved: true,
            selection_changed: true,
            ..CommandOutcome::default()
        };
        outcome.merged(self.scroll_to_caret())
    }

    /// Horizontal scroll (positive = right). Does nothing while wrapping (spec §5.2).
    pub fn scroll_columns(&mut self, delta: i32) -> CommandOutcome {
        if self.engine.config().is_wrapped() {
            return CommandOutcome::default();
        }
        let next = (i64::from(self.viewport.scroll_col) + i64::from(delta)).max(0);
        let next = u32::try_from(next).unwrap_or(0);
        if next == self.viewport.scroll_col {
            return CommandOutcome::default();
        }
        self.viewport.scroll_col = next;
        self.invalidate(Invalidation::Region(RegionKind::TextArea));
        CommandOutcome {
            scrolled: true,
            ..CommandOutcome::default()
        }
    }

    /// Replaces a range as a single edit (one Undo reverts it).
    pub fn replace_range(&mut self, start: LogicalPos, end: LogicalPos, text: &str) {
        let (start, end) = pos_min_max(start, end);
        let a = self.to_char_index(start);
        let b = self.to_char_index(end);
        let delta = self.doc.edit(a..b, text);
        self.snapshot = self.engine.apply(&self.doc, &delta);

        // The caret goes right after the inserted text
        let after = CharIndex(a.0 + text.chars().count());
        let pos = self.pos_of_char_index(after);
        self.set_primary(Caret::at(pos));
        self.invalidate(Invalidation::Rows(
            self.snapshot.rows_of_line(delta.dirty_lines.start).start
                ..LayoutRow(self.snapshot.row_count()),
        ));
        // If the line count changes, the line-number digit count may change too
        self.invalidate(Invalidation::Region(RegionKind::Gutter));
    }

    pub(super) fn undo(&mut self) -> CommandOutcome {
        let Some(delta) = self.doc.undo() else {
            return CommandOutcome::default();
        };
        self.snapshot = self.engine.apply(&self.doc, &delta);
        let pos = self.clamp_pos(self.caret().pos);
        self.set_primary(Caret::at(pos));
        self.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
        CommandOutcome {
            edited: true,
            caret_moved: true,
            ..CommandOutcome::default()
        }
    }

    pub(super) fn redo(&mut self) -> CommandOutcome {
        let Some(delta) = self.doc.redo() else {
            return CommandOutcome::default();
        };
        self.snapshot = self.engine.apply(&self.doc, &delta);
        let pos = self.clamp_pos(self.caret().pos);
        self.set_primary(Caret::at(pos));
        self.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
        CommandOutcome {
            edited: true,
            caret_moved: true,
            ..CommandOutcome::default()
        }
    }

    // ---- Clipboard ---------------------------------------------------------

    /// What Copy and Cut act on: the selection, or with none, the caret's whole line
    /// (the same range as selecting the line from the gutter, VS Code style).
    pub(super) fn clipboard_range(&self) -> Option<(LogicalPos, LogicalPos)> {
        let (start, end) = self
            .selection()
            .unwrap_or_else(|| self.whole_line(self.caret().pos.line));
        (start != end).then_some((start, end))
    }

    /// The whole of `line` with its line break; the last line has none.
    pub(super) fn whole_line(&self, line: LogicalLine) -> (LogicalPos, LogicalPos) {
        let start = LogicalPos {
            line,
            byte: ByteOffset(0),
        };
        let end = if line.0 + 1 < self.doc.line_count() {
            LogicalPos {
                line: LogicalLine(line.0 + 1),
                byte: ByteOffset(0),
            }
        } else {
            self.line_end(line)
        };
        (start, end)
    }

    pub(super) fn copy(
        &mut self,
        clipboard: &mut dyn Clipboard,
    ) -> Result<CommandOutcome, ViewError> {
        let Some((start, end)) = self.clipboard_range() else {
            return Ok(CommandOutcome::default());
        };
        let text = self.text_between(start, end);
        clipboard.set_text(&text).map_err(ViewError::Clipboard)?;
        Ok(CommandOutcome::default())
    }

    pub(super) fn cut(
        &mut self,
        clipboard: &mut dyn Clipboard,
    ) -> Result<CommandOutcome, ViewError> {
        let Some((start, end)) = self.clipboard_range() else {
            return Ok(CommandOutcome::default());
        };
        let text = self.text_between(start, end);
        clipboard.set_text(&text).map_err(ViewError::Clipboard)?;
        // Delete the selection itself. Passing a unit to `delete` would lean on the implicit
        // assumption that "the unit is ignored when there is a selection", so specify the
        // range directly here.
        self.replace_range(start, end, "");
        Ok(CommandOutcome {
            edited: true,
            caret_moved: true,
            selection_changed: true,
            ..CommandOutcome::default()
        })
    }

    pub(super) fn paste(
        &mut self,
        clipboard: &mut dyn Clipboard,
    ) -> Result<CommandOutcome, ViewError> {
        let text = clipboard.get_text().map_err(ViewError::Clipboard)?;
        if text.is_empty() {
            return Ok(CommandOutcome::default());
        }
        Ok(self.insert_text(&text))
    }
}
