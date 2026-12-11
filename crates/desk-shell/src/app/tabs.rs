//! The tab bar, dragging a tab and the feedback while dragging.

use super::*;

impl ShellApp {
    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub(super) fn show_tabs(&mut self, ui: &mut egui::Ui) {
        let p = Palette::for_ui(ui);
        let mut switch = None;
        let mut close = None;
        let mut pin = None;
        let mut new_tab = false;
        let preview = self.preview_tab();
        let mut drag_start = None;
        let mut rects = Vec::with_capacity(self.win.docs.len());
        let bar = ui.max_rect();
        let dragging = self.win.drag.as_ref().map(|d| d.tab);
        let can_create = (0..self.providers.len())
            .any(|i| self.provider_on(i) && self.providers[i].can_create());
        // A tab that came to the front (opened, switched to, or left in
        // front by a close) scrolls into view, so it is never active out of
        // sight. A file that starts loading shows its place the same way.
        let reveal_key = (self.win.active, self.win.docs.len(), self.win.pending.len());
        let reveal = self.win.revealed != Some(reveal_key);
        let new_pending = self
            .win
            .revealed
            .is_none_or(|(_, _, pending)| self.win.pending.len() > pending);
        self.win.revealed = Some(reveal_key);
        // The wheel scrolls the row sideways, without Shift.
        ui.style_mut().always_scroll_the_only_direction = true;
        egui::ScrollArea::horizontal()
            .id_salt("tabs_scroll")
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    for (i, doc) in self.win.docs.iter().enumerate() {
                        let active = self.win.active == Some(i);
                        let title = doc.title();
                        let full = if doc.is_dirty() {
                            format!("● {title}")
                        } else {
                            title.clone()
                        };
                        let color = if active || dragging == Some(i) {
                            p.ink
                        } else {
                            p.ink_dim
                        };
                        let font = egui::TextStyle::Small.resolve(ui.style());
                        let measure = |s: &str| {
                            ui.fonts_mut(|f| {
                                f.layout_no_wrap(s.to_string(), font.clone(), color)
                                    .size()
                                    .x
                            })
                        };
                        let name = theme::fit_width(&full, TAB_MAX_WIDTH - 2.0 * TAB_PAD, measure);
                        let cut = name != full;
                        // A cut name fills the cap exactly, so long tabs line up.
                        let width = if cut {
                            TAB_MAX_WIDTH
                        } else {
                            (measure(&name) + 2.0 * TAB_PAD)
                                .ceil()
                                .clamp(TAB_MIN_WIDTH, TAB_MAX_WIDTH)
                        };
                        // Dragged by its name: along the row to reorder, out
                        // of the window to split it off.
                        let (rect, tab) = ui.allocate_exact_size(
                            egui::vec2(width, ui.spacing().interact_size.y),
                            egui::Sense::click_and_drag(),
                        );
                        tab.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, &title)
                        });
                        if tab.hovered() {
                            ui.painter().rect_filled(
                                rect,
                                4.0,
                                ui.visuals().widgets.hovered.weak_bg_fill,
                            );
                        }
                        // The preview tab's name leans, as in VS Code.
                        let mut job = egui::text::LayoutJob::single_section(
                            name,
                            egui::TextFormat {
                                font_id: font,
                                color,
                                italics: preview == Some(i),
                                ..Default::default()
                            },
                        );
                        job.wrap.max_rows = 1;
                        let galley = ui.fonts_mut(|f| f.layout_job(job));
                        let at = egui::pos2(
                            rect.left() + TAB_PAD,
                            rect.center().y - galley.size().y / 2.0,
                        );
                        ui.painter().galley(at, galley, color);
                        // The whole name, where the tab could not show it.
                        let tab = match doc.path() {
                            Some(path) => tab.on_hover_text(path.to_string_lossy()),
                            None if cut => tab.on_hover_text(title),
                            None => tab,
                        };
                        if tab.clicked() {
                            switch = Some(i);
                        }
                        if tab.double_clicked() {
                            pin = Some(i);
                        }
                        if tab.middle_clicked() {
                            close = Some(i);
                        }
                        if tab.drag_started_by(egui::PointerButton::Primary) {
                            drag_start = Some(i);
                        }
                        let x = ui
                            .add(
                                egui::Button::new(RichText::new("✕").small().color(p.ink_dim))
                                    .frame(false),
                            )
                            .on_hover_text("Close tab (Ctrl+W)");
                        if x.clicked() {
                            close = Some(i);
                        }
                        let whole = tab.rect.union(x.rect);
                        if dragging == Some(i) {
                            ui.painter().rect_stroke(
                                whole.expand(2.0),
                                4.0,
                                egui::Stroke::new(1.5_f32, p.accent),
                                egui::StrokeKind::Outside,
                            );
                        }
                        if active {
                            ui.painter().hline(
                                whole.x_range(),
                                ui.max_rect().bottom() + 1.0,
                                egui::Stroke::new(2.0_f32, p.accent),
                            );
                            if reveal && !(new_pending && !self.win.pending.is_empty()) {
                                // A little room beside it, so the next tab
                                // shows it is there.
                                ui.scroll_to_rect(whole.expand2(egui::vec2(24.0, 0.0)), None);
                            }
                        }
                        rects.push(whole);
                        ui.add_space(8.0);
                    }
                    let last_pending = self.win.pending.len().checked_sub(1);
                    for (n, pending) in self.win.pending.iter().enumerate() {
                        let name = pending
                            .path
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default();
                        let font = egui::TextStyle::Small.resolve(ui.style());
                        let name = theme::fit_width(&name, TAB_MAX_WIDTH - 2.0 * TAB_PAD, |s| {
                            ui.fonts_mut(|f| {
                                f.layout_no_wrap(s.to_string(), font.clone(), p.ink_dim)
                                    .size()
                                    .x
                            })
                        });
                        let label = ui.label(RichText::new(name).small().color(p.ink_dim));
                        let spinner = ui.spinner();
                        if reveal && new_pending && Some(n) == last_pending {
                            ui.scroll_to_rect(
                                label
                                    .rect
                                    .union(spinner.rect)
                                    .expand2(egui::vec2(24.0, 0.0)),
                                None,
                            );
                        }
                        ui.add_space(8.0);
                    }
                    if can_create
                        && ui
                            .add(
                                egui::Button::new(RichText::new("+").color(p.ink_dim)).frame(false),
                            )
                            .on_hover_text("New (Ctrl+N)")
                            .clicked()
                    {
                        new_tab = true;
                    }
                });
            });
        self.win.tab_bar = bar;
        self.win.tab_rects = rects;
        if let Some(tab) = drag_start {
            self.win.drag = Some(TabDrag {
                tab,
                last_pos: None,
            });
            switch = Some(tab);
        }
        if let Some(i) = switch {
            self.set_active(Some(i));
        }
        // A double click keeps the preview tab, as in VS Code.
        if pin.is_some() && pin == preview {
            self.win.preview = None;
        }
        if new_tab {
            self.new_document();
        }
        if let Some(i) = close {
            self.request_close_tab(i);
        }
        self.follow_tab_drag(ui.ctx());
    }

    /// While a tab is dragged: show what letting go would do. Once let go:
    /// do it.
    pub(super) fn follow_tab_drag(&mut self, ctx: &egui::Context) {
        let Some(drag) = self.win.drag.as_mut() else {
            return;
        };
        let (pos, down) = ctx.input(|i| (i.pointer.latest_pos(), i.pointer.primary_down()));
        if pos.is_some() {
            drag.last_pos = pos;
        }
        let (tab, at) = (drag.tab, drag.last_pos);
        if tab >= self.win.docs.len() {
            self.win.drag = None;
            return;
        }
        let Some(at) = at else {
            if !down {
                self.win.drag = None;
            }
            return;
        };
        let outcome = self.outcome_at(ctx.content_rect(), at);
        if down {
            self.show_drag_feedback(ctx, tab, at, &outcome);
            return;
        }
        self.win.drag = None;
        self.drop_target = None;
        self.drag_label = None;
        let from = self.win.id;
        match outcome {
            DropOutcome::Reorder { gap } => self.reorder_tab(tab, gap),
            DropOutcome::StayInside | DropOutcome::OnlyTab => {}
            DropOutcome::ToWindow { window, gap } => self.tab_moves.push(TabMove::ToWindow {
                from,
                tab,
                to: self.windows[window].id,
                at: gap,
            }),
            DropOutcome::Split { pos, size } => self.tab_moves.push(TabMove::Split {
                from,
                tab,
                pos: Some(pos),
                size: Some(size),
            }),
        }
    }

    /// What letting go at `at` (this window's points) would do.
    pub(super) fn outcome_at(&self, screen: egui::Rect, at: egui::Pos2) -> DropOutcome {
        let others: Vec<(usize, &ShellWindow)> = (0..self.windows.len())
            .filter(|&i| i != self.cur)
            .map(|i| (i, &self.windows[i]))
            .collect();
        drop_outcome(&self.win, &others, self.last_used, screen, at)
    }

    pub(super) fn show_drag_feedback(
        &mut self,
        ctx: &egui::Context,
        tab: usize,
        at: egui::Pos2,
        outcome: &DropOutcome,
    ) {
        let p = Palette::current(ctx);
        let title = self.win.docs[tab].title();
        ctx.set_cursor_icon(match outcome {
            DropOutcome::StayInside | DropOutcome::OnlyTab => egui::CursorIcon::NoDrop,
            _ => egui::CursorIcon::Grabbing,
        });
        self.drop_target = match outcome {
            DropOutcome::ToWindow { window, gap } => Some(DropTarget {
                window: self.windows[*window].id,
                gap: *gap,
                title: title.clone(),
            }),
            _ => None,
        };
        // Outside this window it cannot draw: a small window of its own
        // follows the pointer there and says what letting go would do.
        let on_screen = self.win.inner_rect.map(|r| r.min + at.to_vec2());
        let label_kind = match outcome {
            DropOutcome::Split { .. } => Some(LabelKind::NewWindow),
            DropOutcome::ToWindow { .. } => Some(LabelKind::AddToWindow),
            DropOutcome::OnlyTab => Some(LabelKind::Nothing),
            DropOutcome::Reorder { .. } | DropOutcome::StayInside => None,
        };
        self.drag_label = match (label_kind, on_screen) {
            (Some(kind), Some(on_screen)) => Some(DragLabel {
                pos: on_screen + egui::vec2(18.0, 18.0),
                outcome: kind,
                title: title.clone(),
            }),
            _ => None,
        };

        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("tab_drag_feedback"),
        ));
        match outcome {
            DropOutcome::Reorder { gap } => {
                // The row lights up, and a bar marks the gap it drops into.
                painter.rect_filled(self.win.tab_bar, 0.0, theme::with_alpha(p.accent, 28));
                if let Some(x) = gap_x(&self.win.tab_rects, *gap) {
                    paint_gap_marker(&painter, x, self.win.tab_bar.y_range(), p.accent);
                }
            }
            DropOutcome::StayInside => {
                // Says where letting go would do something.
                pointer_note(
                    ctx,
                    self.win.id,
                    at,
                    "Nothing happens here",
                    "Drop on the tab row to move it, or outside this window to open it in a new one",
                    p.ink_dim,
                );
            }
            // Outside: the label window and the target window show it.
            _ => {}
        }
    }

    /// The window a tab would land in: lit up, with the gap marked.
    pub(super) fn show_drop_target(&self, ctx: &egui::Context) {
        let Some(target) = &self.drop_target else {
            return;
        };
        if target.window != self.win.id {
            return;
        }
        let p = Palette::current(ctx);
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("tab_drop_target"),
        ));
        let screen = ctx.content_rect();
        painter.rect_filled(screen, 0.0, theme::with_alpha(p.accent, 18));
        painter.rect_stroke(
            screen.shrink(2.0),
            4.0,
            egui::Stroke::new(3.0_f32, p.accent),
            egui::StrokeKind::Inside,
        );
        painter.rect_filled(self.win.tab_bar, 0.0, theme::with_alpha(p.accent, 40));
        if let Some(x) = gap_x(&self.win.tab_rects, target.gap) {
            paint_gap_marker(&painter, x, self.win.tab_bar.y_range(), p.accent);
        }
        let text = format!(
            "Drop to add “{}” here",
            theme::shorten_middle(&target.title, TAB_NAME_CHARS)
        );
        let font = egui::FontId::proportional(18.0);
        let galley = painter.layout_no_wrap(text, font, p.on_accent);
        let pill =
            egui::Rect::from_center_size(screen.center(), galley.size() + egui::vec2(36.0, 20.0));
        painter.rect_filled(pill, 8.0, p.accent);
        painter.galley(pill.center() - galley.size() / 2.0, galley, p.on_accent);
    }
}
