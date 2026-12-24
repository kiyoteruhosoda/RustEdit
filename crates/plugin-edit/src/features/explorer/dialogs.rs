//! Dragging an entry, the rename box and the delete question.

use super::*;

impl FileTree {
    /// While `entry` is dragged: its name follows the pointer, a closed
    /// folder held over opens after a moment, and the tree scrolls near its
    /// edges. `target` is the folder a drop would land in.
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    pub(super) fn show_drag(
        &mut self,
        ui: &mut egui::Ui,
        entry: &Entry,
        target: Option<PathBuf>,
        over: Option<Row>,
        row_rects: &[(PathBuf, egui::Rect)],
        below: egui::Rect,
    ) {
        let ctx = ui.ctx().clone();
        let allowed = target
            .as_deref()
            .is_some_and(|t| can_move_into(&entry.path, t));
        if target.is_some() && !allowed && target.as_deref() != entry.path.parent() {
            // Into itself, or a folder of its own.
            ctx.set_cursor_icon(egui::CursorIcon::NoDrop);
        }
        // Spring a closed folder open.
        let closed = over
            .filter(|r| r.entry.is_dir && !r.expanded && can_move_into(&entry.path, &r.entry.path))
            .map(|r| r.entry.path);
        let held_since = self
            .spring
            .as_ref()
            .filter(|(held, _)| closed.as_ref() == Some(held))
            .map(|(_, since)| *since);
        match (closed, held_since) {
            (Some(dir), Some(since)) => {
                let waited = since.elapsed();
                if waited >= SPRING_OPEN {
                    self.spring = None;
                    self.toggle(&dir);
                } else {
                    ctx.request_repaint_after(SPRING_OPEN - waited);
                }
            }
            (Some(dir), _) => {
                self.spring = Some((dir, Instant::now()));
                ctx.request_repaint_after(SPRING_OPEN);
            }
            (None, _) => self.spring = None,
        }
        let Some(pointer) = ctx.pointer_latest_pos() else {
            return;
        };
        // Scroll near the edges, faster the closer.
        let view = ui.clip_rect();
        let tree_top = row_rects.first().map_or(below.top(), |(_, r)| r.top());
        if view.x_range().contains(pointer.x) {
            let speed = if pointer.y < view.top() + EDGE && tree_top < view.top() {
                (view.top() + EDGE - pointer.y).min(EDGE * 2.0) / 2.0
            } else if pointer.y > view.bottom() - EDGE && below.top() > view.bottom() {
                -(pointer.y - (view.bottom() - EDGE)).min(EDGE * 2.0) / 2.0
            } else {
                0.0
            };
            if speed != 0.0 {
                ui.scroll_with_delta(egui::vec2(0.0, speed));
                ctx.request_repaint();
            }
        }
        // The name under the pointer.
        let icon = if entry.is_dir {
            icons::FOLDER
        } else {
            icons::FILE
        };
        egui::Area::new(egui::Id::unique("explorer_drag"))
            .order(egui::Order::Tooltip)
            .fixed_pos(pointer + egui::vec2(14.0, 6.0))
            .interactable(false)
            .show(&ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.label(format!("{icon}  {}", entry.name));
                });
            });
    }

    /// The edit box of a row being renamed. `Some` with what came of it,
    /// once it is done with and something did.
    pub(super) fn show_rename_box(&mut self, ui: &mut egui::Ui, rect: egui::Rect) -> Option<Click> {
        let renaming = self.renaming.as_mut()?;
        let id = egui::Id::unique("explorer_rename");
        let edit = egui::TextEdit::singleline(&mut renaming.text)
            .id(id)
            .margin(egui::vec2(2.0, 0.0));
        let response = ui.put(rect, edit);
        if renaming.fresh {
            renaming.fresh = false;
            response.request_focus();
            // The name without its extension, as Explorer and VS Code do.
            let stem = match renaming.text.rfind('.') {
                Some(0) | None => renaming.text.chars().count(),
                Some(dot) => renaming.text[..dot].chars().count(),
            };
            if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), id) {
                state
                    .cursor
                    .set_char_range(Some(egui::text::CCursorRange::two(
                        egui::text::CCursor::new(0),
                        egui::text::CCursor::new(stem),
                    )));
                state.store(ui.ctx(), id);
            }
            return None;
        }
        if !response.lost_focus() {
            return None;
        }
        let renaming = self.renaming.take()?;
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            return None;
        }
        let from = renaming.path;
        match self.rename(&from, &renaming.text) {
            Ok(to) if to == from => None,
            Ok(to) => Some(Click::Renamed { from, to }),
            Err(e) => Some(Click::Failed(e)),
        }
    }

    pub(super) fn show_delete_question(&mut self, ctx: &egui::Context) -> Option<Click> {
        let (entry, _) = self
            .confirm_delete
            .clone()
            .filter(|(_, window)| *window == ctx.viewport_id())?;
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("explorer_delete")).show(ctx, |ui| {
            ui.set_max_width(360.0);
            let what = if entry.is_dir {
                format!("Delete the folder “{}” and everything in it?", entry.name)
            } else {
                format!("Delete “{}”?", entry.name)
            };
            ui.label(egui::RichText::new(what).strong());
            ui.label(if cfg!(windows) {
                "It goes to the Recycle Bin."
            } else {
                "This cannot be undone."
            });
            ui.label("Open tabs with unsaved changes stay open.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Delete").clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    answer = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    answer = Some(false);
                }
            });
        });
        if modal.should_close() && answer.is_none() {
            answer = Some(false);
        }
        match answer? {
            true => {
                self.confirm_delete = None;
                Some(match self.delete(&entry.path) {
                    Ok(()) => Click::Deleted(entry.path),
                    Err(e) => Click::Failed(e),
                })
            }
            false => {
                self.confirm_delete = None;
                None
            }
        }
    }
}
