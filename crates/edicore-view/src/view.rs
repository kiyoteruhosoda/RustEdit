//! The View layer itself — caret, editing, selection, clipboard (spec §12 M4/M5).

use std::sync::Arc;

use edicore_layout::{
    Affinity, CharIndex, Column, Document, FontMetrics, LayoutConfig, LayoutEngine, LayoutPos,
    LayoutRow, LayoutSnapshot, LogicalPos,
};
use edicore_render::{
    ClientPos, FullRedrawReason, Invalidation, InvalidationSet, RegionKind, Viewport,
};
use edicore_text::{ByteOffset, LogicalLine};

use crate::caret::{pos_le, pos_min_max, Caret};
use crate::clipboard::{Clipboard, ClipboardError};
use crate::command::{CommandOutcome, DeleteUnit, Motion, ViewCommand};
use crate::word::{next_word_boundary, prev_word_boundary, word_range_at};

/// A View operation failure.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ViewError {
    Clipboard(ClipboardError),
}

impl std::fmt::Display for ViewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ViewError::Clipboard(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ViewError {}

/// The View for a minimal practical editor (spec §12 M4/M5).
///
/// Responsible for making "open, edit, select, copy/paste, save" work.
/// It knows nothing of key input or mouse messages and accepts only [`ViewCommand`]s.
pub struct EditorView {
    doc: Document,
    engine: LayoutEngine,
    snapshot: Arc<LayoutSnapshot>,
    viewport: Viewport,
    /// Carets. The first is the primary (one caret in the first version, per spec §13 #4)
    carets: Vec<Caret>,
    overwrite: bool,
    invalidation: InvalidationSet,
    /// Set by a click on the line numbers: the line a drag selects whole lines from.
    line_drag: Option<LogicalLine>,
}

impl EditorView {
    /// A view of an empty document.
    #[must_use]
    pub fn new(config: LayoutConfig, metrics: FontMetrics, viewport: Viewport) -> EditorView {
        EditorView::with_document(Document::new(), config, metrics, viewport)
    }

    /// Creates a view from an existing document.
    #[must_use]
    pub fn with_document(
        doc: Document,
        config: LayoutConfig,
        metrics: FontMetrics,
        viewport: Viewport,
    ) -> EditorView {
        let mut engine = LayoutEngine::new(config, metrics);
        let snapshot = engine.rebuild_all(&doc);
        let mut view = EditorView {
            doc,
            engine,
            snapshot,
            viewport,
            carets: vec![Caret::at(LogicalPos {
                line: LogicalLine(0),
                byte: ByteOffset(0),
            })],
            overwrite: false,
            invalidation: InvalidationSet::new(),
            line_drag: None,
        };
        view.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
        view
    }

    #[must_use]
    pub fn document(&self) -> &Document {
        &self.doc
    }

    #[must_use]
    pub fn snapshot(&self) -> &Arc<LayoutSnapshot> {
        &self.snapshot
    }

    #[must_use]
    pub fn viewport(&self) -> &Viewport {
        &self.viewport
    }

    #[must_use]
    pub fn overwrite(&self) -> bool {
        self.overwrite
    }

    /// The primary caret.
    #[must_use]
    pub fn caret(&self) -> Caret {
        self.carets
            .first()
            .copied()
            .unwrap_or(Caret::at(LogicalPos {
                line: LogicalLine(0),
                byte: ByteOffset(0),
            }))
    }

    /// All carets.
    #[must_use]
    pub fn carets(&self) -> &[Caret] {
        &self.carets
    }

    /// Layout position of the primary caret.
    #[must_use]
    pub fn caret_layout_pos(&self) -> LayoutPos {
        self.caret().layout_pos(&self.snapshot)
    }

    /// Selection of the primary caret (normalized).
    #[must_use]
    pub fn selection(&self) -> Option<(LogicalPos, LogicalPos)> {
        self.caret().selection()
    }

    /// Text of the selection.
    #[must_use]
    pub fn selected_text(&self) -> Option<String> {
        let (start, end) = self.selection()?;
        Some(self.text_between(start, end))
    }

    /// Takes the accumulated invalidated regions (taking them clears them).
    pub fn take_invalidation(&mut self) -> InvalidationSet {
        std::mem::take(&mut self.invalidation)
    }

    /// Adds an invalidated region.
    pub fn invalidate(&mut self, inv: Invalidation) {
        self.invalidation.push(inv);
    }

    /// Resize the viewport (spec §5.2 / E-12).
    ///
    /// Safe to call every frame with the same size: it also catches what
    /// changes the room for text without the window changing size — a font
    /// size (character width) or a line count needing another gutter digit —
    /// so `WrapMode::WindowWidth` always wraps at the right edge. While
    /// wrapping, horizontal scroll stays at 0.
    pub fn resize(&mut self, width: i32, height: i32) -> CommandOutcome {
        let gutter =
            edicore_render::gutter_width_for(self.doc.line_count(), self.viewport.metrics, 3);
        let mut probe = self.viewport;
        probe.width = width;
        probe.height = height;
        probe.gutter_width = gutter;
        if self.viewport.width == width
            && self.viewport.height == height
            && self.viewport.gutter_width == gutter
            && self.engine.config().window_columns == probe.visible_column_capacity().max(2)
        {
            return CommandOutcome::default();
        }
        self.viewport.width = width;
        self.viewport.height = height;
        self.viewport.gutter_width = gutter;
        let columns = self.viewport.visible_column_capacity();
        if let Some(snap) = self.engine.set_window_columns(&self.doc, columns) {
            self.snapshot = snap;
        }
        if self.engine.config().is_wrapped() {
            // No horizontal scrolling while wrapping (spec §5.2)
            self.viewport.scroll_col = 0;
        }
        self.clamp_scroll();
        self.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
        CommandOutcome {
            scrolled: true,
            ..CommandOutcome::default()
        }
    }

    /// Font / DPI change (spec §8.3).
    pub fn set_metrics(&mut self, metrics: FontMetrics) {
        if self.viewport.metrics == metrics {
            return;
        }
        self.viewport.metrics = metrics;
        // Hidden (0) stays hidden even when the font changes
        if self.viewport.ruler_height > 0 {
            self.viewport.ruler_height = metrics.line_height;
        }
        self.engine.set_metrics(metrics);
        self.snapshot = self.engine.rebuild_all(&self.doc);
        self.invalidate(Invalidation::All(FullRedrawReason::MetricsChanged));
    }

    /// Makes the next input start a new Undo group (on save).
    pub fn break_undo_group(&mut self) {
        self.doc.break_undo_group();
    }

    /// Line ending used for subsequent newline inserts. The text itself is converted with
    /// `replace_range`.
    pub fn set_line_endings(&mut self, policy: edicore_text::LineEndingPolicy) {
        self.doc.set_line_endings(policy);
    }

    /// Toggles the ruler display (spec §9.6).
    pub fn set_ruler_visible(&mut self, visible: bool) {
        let height = if visible {
            self.viewport.metrics.line_height
        } else {
            0
        };
        if self.viewport.ruler_height != height {
            self.viewport.ruler_height = height;
            self.clamp_scroll();
            self.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
        }
    }

    /// Changes the layout config (wrapping, tab width, etc.).
    pub fn set_layout_config(&mut self, config: LayoutConfig) {
        if *self.engine.config() == config {
            return;
        }
        self.engine.set_config(config);
        self.snapshot = self.engine.rebuild_all(&self.doc);
        self.clamp_scroll();
        self.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
    }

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

    fn insert_text(&mut self, text: &str) -> CommandOutcome {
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
    fn line_block(&self) -> Option<(LogicalLine, LogicalLine)> {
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
    fn selected_lines(&self) -> Option<(LogicalLine, LogicalLine)> {
        let (start, end) = self.selection()?;
        let last = if end.byte.0 == 0 && end.line.0 > start.line.0 {
            LogicalLine(end.line.0 - 1)
        } else {
            end.line
        };
        Some((start.line, last))
    }

    fn indent(&mut self, text: &str) -> CommandOutcome {
        match self.line_block() {
            Some((first, last)) if !text.is_empty() => {
                self.edit_lines(first, last, |line| Some(format!("{text}{line}")))
            }
            _ => self.insert_text(text),
        }
    }

    fn unindent(&mut self, chars: &str) -> CommandOutcome {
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
    fn edit_lines(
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

    fn delete(&mut self, unit: DeleteUnit) -> CommandOutcome {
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

    fn undo(&mut self) -> CommandOutcome {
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

    fn redo(&mut self) -> CommandOutcome {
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
    fn clipboard_range(&self) -> Option<(LogicalPos, LogicalPos)> {
        let (start, end) = self
            .selection()
            .unwrap_or_else(|| self.whole_line(self.caret().pos.line));
        (start != end).then_some((start, end))
    }

    /// The whole of `line` with its line break; the last line has none.
    fn whole_line(&self, line: LogicalLine) -> (LogicalPos, LogicalPos) {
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

    fn copy(&mut self, clipboard: &mut dyn Clipboard) -> Result<CommandOutcome, ViewError> {
        let Some((start, end)) = self.clipboard_range() else {
            return Ok(CommandOutcome::default());
        };
        let text = self.text_between(start, end);
        clipboard.set_text(&text).map_err(ViewError::Clipboard)?;
        Ok(CommandOutcome::default())
    }

    fn cut(&mut self, clipboard: &mut dyn Clipboard) -> Result<CommandOutcome, ViewError> {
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

    fn paste(&mut self, clipboard: &mut dyn Clipboard) -> Result<CommandOutcome, ViewError> {
        let text = clipboard.get_text().map_err(ViewError::Clipboard)?;
        if text.is_empty() {
            return Ok(CommandOutcome::default());
        }
        Ok(self.insert_text(&text))
    }

    // ---- Caret movement ----------------------------------------------------

    #[expect(clippy::too_many_lines, reason = "legacy")]
    fn move_caret(&mut self, motion: Motion, select: bool) -> CommandOutcome {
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
    fn move_rows(&self, mut caret: Caret, delta: i64) -> Caret {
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
    fn row_edge(&self, caret: Caret, end: bool) -> LogicalPos {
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
    fn line_start_smart(&self, pos: LogicalPos) -> LogicalPos {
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
    fn line_end(&self, line: LogicalLine) -> LogicalPos {
        let len = self.doc.line(line).len_bytes();
        let byte = u32::try_from(len).unwrap_or(0);
        let limit = self.snapshot.line_truncated_at(line).unwrap_or(byte);
        LogicalPos {
            line,
            byte: ByteOffset(byte.min(limit)),
        }
    }

    fn set_caret_logical(&mut self, pos: LogicalPos, select: bool) -> CommandOutcome {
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

    fn select_all(&mut self) -> CommandOutcome {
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

    fn select_word_at(&mut self, at: ClientPos) -> CommandOutcome {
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

    fn select_line_at(&mut self, at: ClientPos) -> CommandOutcome {
        let pos = self.hit_test(at);
        self.select_lines(pos.line, pos.line)
    }

    /// Whether `at` is on the line numbers (the gutter left of the text).
    fn on_line_numbers(&self, at: ClientPos) -> bool {
        let gutter = self.viewport.gutter_rect();
        gutter.w > 0 && at.x >= gutter.x && at.x < gutter.x + gutter.w && at.y >= gutter.y
    }

    /// A click on a line number selects that whole line (VS Code style); with Shift it
    /// extends the selection by whole lines. Dragging from there keeps selecting lines.
    fn click_line_number(&mut self, at: ClientPos, extend: bool) -> CommandOutcome {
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
    fn select_lines(&mut self, from: LogicalLine, to: LogicalLine) -> CommandOutcome {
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

    // ---- Scrolling ---------------------------------------------------------

    fn scroll_lines(&mut self, delta: i32) -> CommandOutcome {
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

    fn clamp_scroll(&mut self) {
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

    fn set_primary(&mut self, caret: Caret) {
        if self.carets.is_empty() {
            self.carets.push(caret);
        } else {
            self.carets[0] = caret;
        }
    }

    fn invalidate_caret_row(&mut self) {
        let row = self.caret_layout_pos().row;
        self.invalidate(Invalidation::Rows(row..LayoutRow(row.0 + 1)));
    }

    fn clamp_pos(&self, pos: LogicalPos) -> LogicalPos {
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

    fn prev_grapheme(&self, pos: LogicalPos) -> LogicalPos {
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

    fn next_grapheme(&self, pos: LogicalPos) -> LogicalPos {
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

    fn word_left(&self, pos: LogicalPos) -> LogicalPos {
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

    fn word_right(&self, pos: LogicalPos) -> LogicalPos {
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

    fn to_char_index(&self, pos: LogicalPos) -> CharIndex {
        let line_start = self.doc.line_to_char(pos.line).0;
        let text: String = self.doc.line(pos.line).into();
        let mut byte = (pos.byte.0 as usize).min(text.len());
        while byte > 0 && !text.is_char_boundary(byte) {
            byte -= 1;
        }
        CharIndex(line_start + text[..byte].chars().count())
    }

    fn pos_of_char_index(&self, ch: CharIndex) -> LogicalPos {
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

    fn text_between(&self, start: LogicalPos, end: LogicalPos) -> String {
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
