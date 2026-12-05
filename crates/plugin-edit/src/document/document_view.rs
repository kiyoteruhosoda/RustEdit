//! TextDocument as a shell document: the DocumentView implementation.

use super::*;

impl DocumentView for TextDocument {
    fn title(&self) -> String {
        self.first_line_name().unwrap_or_else(|| self.title.clone())
    }

    fn given_title(&self) -> String {
        self.title.clone()
    }

    fn poll(&mut self, ctx: &egui::Context, actions: &mut Actions) {
        // Not drawn last pass: its tab was left, so what was being composed stays here.
        if !self.preedit.is_empty() && self.shown_pass + 1 < ctx.cumulative_pass_nr() {
            self.commit_preedit();
            self.flush_outcome(actions);
        }
    }

    fn file_types(&self) -> Vec<FileType> {
        vec![text_files()]
    }

    fn suggested_file_name(&self) -> Option<String> {
        match &self.path {
            Some(path) => path.file_name().map(|n| n.to_string_lossy().to_string()),
            None => self.first_line_name().and_then(|n| file_name_from(&n)),
        }
    }

    fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn is_dirty(&self) -> bool {
        // An Untitled tab typed in and emptied again holds nothing to lose.
        if self.path.is_none() && self.view.document().len_bytes() == 0 {
            return false;
        }
        self.force_dirty || self.view.document().undo_state() != self.saved_state
    }

    fn can_save(&self) -> bool {
        true
    }

    fn save(&mut self, path: Option<&Path>) -> Result<(), String> {
        let target = path
            .map(Path::to_path_buf)
            .or_else(|| self.path.clone())
            .ok_or_else(|| "The document has no file name.".to_string())?;
        let text = self.view.document().to_string();
        let bytes = encoding::encode(&text, self.encoding).map_err(|c| {
            format!(
                "{} cannot hold the character “{c}”. Choose UTF-8 in the status bar, then save.",
                self.encoding
            )
        })?;
        write_atomic(&target, &bytes)?;
        self.title = title_of(&target);
        self.path = Some(target.clone());
        self.saved_state = self.view.document().undo_state();
        self.view.break_undo_group();
        self.force_dirty = false;
        self.disk_mtime = std::fs::metadata(&target).and_then(|m| m.modified()).ok();
        self.disk_question = None;
        self.open_warning = None;
        Ok(())
    }

    fn follow_move(&mut self, to: &Path) -> bool {
        self.title = title_of(to);
        self.path = Some(to.to_path_buf());
        // A rename keeps the file's time, so a later change on disk still
        // shows; read it again in case the new place is another drive.
        if let Ok(mtime) = std::fs::metadata(to).and_then(|m| m.modified()) {
            self.disk_mtime = Some(mtime);
        }
        true
    }

    fn reload(&mut self) -> Result<(), String> {
        let Some(path) = self.path.clone() else {
            return Err("The document has no file to reload from.".to_string());
        };
        let loaded = load_file(&path)?;
        self.view = Self::build(loaded.document, &self.shared);
        self.forget_widest();
        self.encoding = loaded.encoding;
        self.saved_state = self.view.document().undo_state();
        self.force_dirty = false;
        self.disk_mtime = loaded.mtime;
        self.disk_question = None;
        self.open_warning = loaded.lossy.then(lossy_warning);
        Ok(())
    }

    fn show(&mut self, ui: &mut egui::Ui, take_focus: bool, actions: &mut Actions) {
        self.shared.borrow_mut().ctx = Some(ui.ctx().clone());
        if let Some(warning) = self.open_warning.take() {
            actions.error(warning);
        }

        self.shown_pass = ui.ctx().cumulative_pass_nr();

        let rect = ui.available_rect_before_wrap();
        let id = ui.id().with("text_document");
        let resp = ui.interact(rect, id, Sense::click_and_drag());
        if take_focus || resp.clicked() || resp.drag_started() {
            resp.request_focus();
        }
        let focused = resp.has_focus();
        // A composition is committed where it is before anything moves the caret under it: a
        // mouse press anywhere, the window losing focus, or the keyboard going elsewhere.
        let pressed = ui.input(|i| i.pointer.any_pressed());
        let window_focused = ui.input(|i| i.focused);
        if pressed || !window_focused || !focused {
            self.commit_preedit();
        }
        if focused {
            // Tab and the arrows belong to the text, not to focus navigation.
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: false,
                    },
                );
            });
        }

        let font = self.sync_layout(ui, rect, actions.window());
        if focused {
            self.handle_keyboard(ui);
        }
        self.handle_pointer(ui, rect, &resp);
        self.show_context_menu(&resp, actions);
        if resp.hovered() {
            let over_text = resp.hover_pos().is_some_and(|p| {
                let text = self.view.viewport().text_area_rect();
                let x = (p.x - rect.left()) as i32;
                let y = (p.y - rect.top()) as i32;
                // Not over the scrollbar under the text.
                x >= text.x && x < text.x + text.w && y < text.y + text.h
            });
            if over_text {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
            }
        }

        if let Some(text) = self.pending_copy.take() {
            ui.ctx().copy_text(text);
        }

        self.sync_sources(focused);
        self.paint(ui, rect, font.clone());
        self.paint_hbar(ui, rect);
        self.paint_preedit(ui, rect, &font);

        if focused {
            let ime = ime_area(rect, self.caret_offset(), self.view.viewport().metrics);
            ui.ctx().output_mut(|o| o.ime = Some(ime));
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(BLINK_MS as u64));
        }

        self.flush_outcome(actions);
    }

    fn status(&mut self, ui: &mut egui::Ui, _actions: &mut Actions) {
        let mut choice = None;
        let can_reopen = self.can_reopen();
        ui.menu_button(self.encoding.label(), |ui| {
            if self.path.is_some() {
                desk_ui::theme::section_label(ui, "Reopen with");
                for encoding in TextEncoding::ALL {
                    let item = ui
                        .add_enabled(can_reopen, egui::Button::new(encoding.label()))
                        .on_disabled_hover_text("Save or undo the changes first");
                    if item.clicked() {
                        choice = Some(EncodingChoice::Reopen(encoding));
                        ui.close_menu();
                    }
                }
                ui.separator();
            }
            desk_ui::theme::section_label(ui, "Save with");
            for encoding in TextEncoding::ALL {
                if ui
                    .radio(self.encoding == encoding, encoding.label())
                    .clicked()
                {
                    choice = Some(EncodingChoice::Save(encoding));
                    ui.close_menu();
                }
            }
        })
        .response
        .on_hover_text("Encoding: reopen the file as another, or save in another");
        match choice {
            Some(EncodingChoice::Reopen(encoding)) => match self.reopen_with(encoding) {
                Ok(()) => _actions.emit(Event::Edited),
                Err(e) => _actions.error(e),
            },
            Some(EncodingChoice::Save(encoding)) => self.save_with(encoding),
            None => {}
        }
        ui.separator();
        let current = self.view.document().line_endings();
        let mut convert = None;
        ui.menu_button(line_ending_label(current), |ui| {
            for target in [LineEndingPolicy::Lf, LineEndingPolicy::Crlf] {
                let label = match target {
                    LineEndingPolicy::Crlf => "CRLF (Windows)",
                    _ => "LF (Unix, macOS)",
                };
                if ui.radio(current == target, label).clicked() {
                    convert = Some(target);
                    ui.close_menu();
                }
            }
        })
        .response
        .on_hover_text("Line endings. Choose one to convert the whole file");
        if let Some(target) = convert
            && target != current
        {
            self.convert_line_endings(target);
            self.flush_outcome(_actions);
        }
        ui.separator();
        ui.label(self.code_at_caret())
            .on_hover_text("The character at the caret");
        ui.separator();
        let caret = self.view.caret();
        ui.label(format!(
            "Ln {}, Col {}",
            desk_ui::theme::format_count(u64::from(caret.pos.line.0) + 1),
            u64::from(self.view.caret_layout_pos().col.0) + 1
        ));
        if self.view.overwrite() {
            ui.separator();
            ui.label("Overwrite");
        }
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}
