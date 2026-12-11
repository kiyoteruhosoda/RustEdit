//! Input: IME composition, commands, keyboard, pointer and scrolling past the edge.

use super::*;

impl TextDocument {
    /// Text being composed by the IME and not yet in the document.
    pub fn preedit(&self) -> &str {
        &self.preedit
    }

    /// Commit what the IME is composing where the caret is now, and have the IME drop it.
    /// Called before a click moves the caret, and when the tab or window is left, so the
    /// composition stays where it was typed.
    pub fn commit_preedit(&mut self) {
        if self.preedit.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.preedit);
        self.exec(&ViewCommand::InsertText(text.clone()));
        desk_shell::ime::cancel_composition();
        self.taken_preedit = Some(text);
    }

    /// Run an editing command from outside the input loop (a menu, a plugin).
    pub fn exec(&mut self, command: &ViewCommand) {
        let mut clipboard = FrameClipboard::default();
        if let Ok(outcome) = self.view.apply(command, &mut clipboard) {
            self.note_outcome(outcome);
        }
        if let Some(text) = clipboard.outgoing {
            self.pending_copy = Some(text);
        }
    }

    /// Select a range and bring it into view.
    pub fn select(&mut self, start: LogicalPos, end: LogicalPos) {
        let outcome = self.view.select_range(start, end);
        self.note_outcome(outcome);
    }

    /// Replace the selection, or insert at the caret when there is none.
    pub fn replace_selection(&mut self, text: &str) {
        self.exec(&ViewCommand::InsertText(text.to_string()));
    }

    /// Replace the whole document as one undo step.
    pub fn replace_all_text(&mut self, text: &str) {
        let doc = self.view.document();
        let last = edicore_text::LogicalLine(doc.line_count().saturating_sub(1));
        let line: String = doc.line(last).into();
        let end = LogicalPos {
            line: last,
            byte: edicore_text::ByteOffset(u32::try_from(line.len()).unwrap_or(u32::MAX)),
        };
        let start = LogicalPos {
            line: edicore_text::LogicalLine(0),
            byte: edicore_text::ByteOffset(0),
        };
        self.view.replace_range(start, end, text);
        self.note_outcome(CommandOutcome {
            edited: true,
            caret_moved: true,
            ..CommandOutcome::default()
        });
    }

    pub(super) fn note_outcome(&mut self, outcome: CommandOutcome) {
        self.pending_outcome = self.pending_outcome.merged(outcome);
        self.last_activity = Instant::now();
    }

    pub(super) fn flush_outcome(&mut self, actions: &mut Actions) {
        let outcome = std::mem::take(&mut self.pending_outcome);
        if outcome.edited {
            actions.emit(Event::Edited);
        }
        if outcome.edited || outcome.caret_moved || outcome.selection_changed {
            actions.emit(Event::CursorMoved);
        }
    }

    pub(super) fn apply(&mut self, command: &ViewCommand, clipboard: &mut FrameClipboard) {
        let scroll = !matches!(command, ViewCommand::ScrollLines(_));
        if let Ok(outcome) = self.view.apply(command, clipboard) {
            let moved = outcome.edited || outcome.caret_moved;
            self.note_outcome(outcome);
            if scroll && moved {
                let scrolled = self.view.scroll_to_caret();
                self.note_outcome(scrolled);
            }
        }
    }

    pub(super) fn handle_keyboard(&mut self, ui: &egui::Ui) {
        let events = ui.input(|i| i.events.clone());
        let mut clipboard = FrameClipboard::default();
        // Shift+Space over several lines unindents; the space it also types is dropped.
        let mut swallow_space = false;
        for event in events {
            match event {
                InputEvent::Text(text) if swallow_space && keys::is_space(&text) => {
                    swallow_space = false;
                }
                InputEvent::Text(text) if self.preedit.is_empty() => {
                    self.apply(&keys::command_for_text(text), &mut clipboard);
                }
                InputEvent::Key {
                    key: egui::Key::Space,
                    pressed: true,
                    modifiers,
                    ..
                } if self.preedit.is_empty()
                    && modifiers.shift
                    && !(modifiers.command || modifiers.ctrl || modifiers.alt)
                    && self.view.selection_spans_lines() =>
                {
                    swallow_space = true;
                    let command = ViewCommand::Unindent(keys::SPACES.to_string());
                    self.apply(&command, &mut clipboard);
                }
                InputEvent::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } if self.preedit.is_empty() => {
                    if let Some(command) = command_for_key(key, modifiers) {
                        self.apply(&command, &mut clipboard);
                    }
                }
                InputEvent::Copy => self.apply(&ViewCommand::Copy, &mut clipboard),
                InputEvent::Cut => self.apply(&ViewCommand::Cut, &mut clipboard),
                InputEvent::Paste(text) => {
                    clipboard.incoming = text;
                    self.apply(&ViewCommand::Paste, &mut clipboard);
                }
                // An empty pre-edit is also how a dismissed IME shows up: egui
                // no longer passes on `Disabled`.
                InputEvent::Ime(ImeEvent::Preedit { text, .. }) => {
                    if !text.is_empty() {
                        self.taken_preedit = None;
                    }
                    self.preedit = text;
                }
                InputEvent::Ime(ImeEvent::Commit(text)) => {
                    self.preedit.clear();
                    if self.taken_preedit.take().as_ref() != Some(&text) {
                        self.apply(&keys::command_for_text(text), &mut clipboard);
                    }
                }
                _ => {}
            }
        }
        if let Some(text) = clipboard.outgoing {
            self.pending_copy = Some(text);
        }
    }

    pub(super) fn handle_pointer(
        &mut self,
        ui: &egui::Ui,
        rect: egui::Rect,
        resp: &egui::Response,
    ) {
        let mut clipboard = FrameClipboard::default();
        let client = |pos: egui::Pos2| ClientPos {
            x: (pos.x - rect.left()) as i32,
            y: (pos.y - rect.top()) as i32,
        };
        let overview = self.view.viewport().overview_rect();
        let press = ui.input(|i| i.pointer.primary_pressed());
        if let Some(pos) = resp.interact_pointer_pos() {
            let at = client(pos);
            let local = pos - rect.min.to_vec2();
            let on_hbar = (press || self.dragging_hbar.is_some())
                && at.x < overview.x
                && self.handle_hbar(ui, local, press);
            if press {
                self.dragging_overview = !on_hbar && at.x >= overview.x;
            }
            if on_hbar {
                // The scrollbar took it.
            } else if self.dragging_overview {
                if ui.input(|i| i.pointer.primary_down()) {
                    let total = self.view.snapshot().row_count();
                    let capacity = self.view.viewport().visible_row_capacity();
                    let fraction = (at.y as f32 / overview.h.max(1) as f32).clamp(0.0, 1.0);
                    let row = (fraction * total as f32) as u32;
                    let outcome = self.view.scroll_to_row(row.saturating_sub(capacity / 2));
                    self.note_outcome(outcome);
                }
            } else if resp.triple_clicked() {
                self.apply(&ViewCommand::SelectLineAt { at }, &mut clipboard);
            } else if resp.double_clicked() {
                self.apply(&ViewCommand::SelectWordAt { at }, &mut clipboard);
            } else if press && ui.rect_contains_pointer(rect) {
                let select = ui.input(|i| i.modifiers.shift);
                self.apply(&ViewCommand::ClickAt { at, select }, &mut clipboard);
            } else if resp.dragged() {
                let dt = ui.input(|i| i.stable_dt).min(MAX_DRAG_STEP_SECS);
                if self.scroll_past_edge(at, dt) {
                    // The pointer may stay still: keep going without it.
                    ui.ctx().request_repaint();
                }
                let at = self.inside_text_area(at);
                self.apply(&ViewCommand::DragTo { at }, &mut clipboard);
            }
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            self.dragging_overview = false;
            self.drag_rows = 0.0;
            self.drag_cols = 0.0;
        }

        if ui.rect_contains_pointer(rect) {
            let delta = raw_wheel_delta(ui);
            let shift = ui.input(|i| i.modifiers.shift);
            let metrics = self.view.viewport().metrics;
            // A sideways wheel, or Shift with an ordinary one.
            let (dx, dy) = if shift {
                (delta.y, 0.0)
            } else {
                (delta.x, delta.y)
            };
            self.wheel_rows += -dy / metrics.line_height as f32;
            self.wheel_cols += -dx / metrics.char_width as f32;
            let rows = self.wheel_rows.trunc();
            let cols = self.wheel_cols.trunc();
            if rows != 0.0 {
                self.wheel_rows -= rows;
                let outcome = self
                    .view
                    .apply(&ViewCommand::ScrollLines(rows as i32), &mut clipboard);
                if let Ok(outcome) = outcome {
                    self.pending_outcome = self.pending_outcome.merged(outcome);
                }
            }
            if cols != 0.0 {
                self.wheel_cols -= cols;
                self.view.scroll_columns(cols as i32);
            }
        }
    }

    /// A selection drag with the pointer past the text's edge scrolls that
    /// way, faster the further out it is. True while it is scrolling.
    pub(super) fn scroll_past_edge(&mut self, at: ClientPos, dt: f32) -> bool {
        let vp = self.view.viewport();
        let area = vp.text_area_rect();
        let line = vp.metrics.line_height.max(1) as f32;
        let char_w = vp.metrics.char_width.max(1) as f32;
        let rows = edge_scroll_speed(at.y as f32, area.y as f32, (area.y + area.h) as f32, line);
        let cols = edge_scroll_speed(at.x as f32, area.x as f32, (area.x + area.w) as f32, char_w);
        if rows == 0.0 {
            self.drag_rows = 0.0;
        }
        if cols == 0.0 {
            self.drag_cols = 0.0;
        }
        if rows == 0.0 && cols == 0.0 {
            return false;
        }
        self.drag_rows += rows * dt;
        self.drag_cols += cols * dt;
        let whole_rows = self.drag_rows.trunc();
        if whole_rows != 0.0 {
            self.drag_rows -= whole_rows;
            let top = i64::from(self.view.viewport().scroll_row) + whole_rows as i64;
            let outcome = self
                .view
                .scroll_to_row(u32::try_from(top.max(0)).unwrap_or(0));
            self.note_outcome(outcome);
        }
        let whole_cols = self.drag_cols.trunc();
        if whole_cols != 0.0 {
            self.drag_cols -= whole_cols;
            let outcome = self.view.scroll_columns(whole_cols as i32);
            self.note_outcome(outcome);
        }
        true
    }

    /// The nearest point inside the rows and columns in view: dragging past
    /// the edge selects up to it, and the scrolling brings more in.
    pub(super) fn inside_text_area(&self, at: ClientPos) -> ClientPos {
        let vp = self.view.viewport();
        let area = vp.text_area_rect();
        let line = vp.metrics.line_height.max(1);
        let rows = i32::try_from(vp.visible_row_capacity().max(1)).unwrap_or(1);
        let bottom = (area.y + rows * line).min(area.y + area.h).max(area.y + 1);
        ClientPos {
            x: at.x.clamp(area.x, (area.x + area.w - 1).max(area.x)),
            y: at.y.clamp(area.y, bottom - 1),
        }
    }

    /// Client position of the caret's top-left, in points from the widget.
    pub(super) fn caret_offset(&self) -> egui::Vec2 {
        let vp = self.view.viewport();
        let pos = self.view.caret_layout_pos();
        let text = vp.text_area_rect();
        let col = i64::from(pos.col.0) - i64::from(vp.scroll_col);
        let row = i64::from(pos.row.0) - i64::from(vp.scroll_row);
        egui::vec2(
            text.x as f32 + col as f32 * vp.metrics.char_width as f32,
            text.y as f32 + row as f32 * vp.metrics.line_height as f32,
        )
    }
}

/// The wheel's movement this frame, in points and not smoothed. egui 0.35
/// dropped `InputState::raw_scroll_delta`; its smoothed delta also turns
/// Shift+wheel sideways itself, which `handle_pointer` does on its own.
/// Ctrl+wheel is left out: the shell steps through the tabs with it.
fn raw_wheel_delta(ui: &egui::Ui) -> egui::Vec2 {
    let line = ui.ctx().options(|o| o.input_options.line_scroll_speed);
    ui.input(|i| {
        let page = i.viewport_rect().height();
        i.events
            .iter()
            .fold(egui::Vec2::ZERO, |sum, event| match event {
                egui::Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                    ..
                } if !modifiers.command => {
                    sum + match unit {
                        egui::MouseWheelUnit::Point => *delta,
                        egui::MouseWheelUnit::Line => *delta * line,
                        egui::MouseWheelUnit::Page => *delta * page,
                    }
                }
                _ => sum,
            })
    })
}
