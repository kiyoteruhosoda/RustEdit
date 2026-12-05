//! Sections of the search panel: highlight patterns, bookmarks and the filter pipeline.

use super::*;

/// R-8: editor for the standing colour-coded highlight patterns.
///
/// These are independent of the search: they stay on screen across searches
/// and tabs, which is the point — marking every `ERROR` red while you search
/// for something else is exactly the workflow a log viewer needs.
#[expect(clippy::too_many_lines, reason = "legacy")]
pub(super) fn show_highlight_patterns(
    ui: &mut egui::Ui,
    state: &mut AppState,
    current: HighlightPatternDto,
) {
    egui::CollapsingHeader::new(format!("Highlights {}", state.highlight_patterns.len()))
        .id_salt("highlight_patterns_section")
        .show(ui, |ui| {
            let mut changed = false;
            let mut remove_idx: Option<usize> = None;
            for (idx, pattern) in state.highlight_patterns.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    if ui.checkbox(&mut pattern.enabled, "").changed() {
                        changed = true;
                    }
                    let palette = Palette::for_ui(ui);
                    let swatch = super::super::highlight_slot_color(pattern.color, palette);
                    egui::ComboBox::from_id_salt(("highlight_color", idx))
                        .width(74.0)
                        .selected_text(
                            egui::RichText::new(
                                super::super::HIGHLIGHT_PALETTE_NAMES[(pattern.color as usize)
                                    % super::super::HIGHLIGHT_PALETTE_NAMES.len()],
                            )
                            .background_color(swatch),
                        )
                        .show_ui(ui, |ui| {
                            for (slot, name) in
                                super::super::HIGHLIGHT_PALETTE_NAMES.iter().enumerate()
                            {
                                let label = egui::RichText::new(*name).background_color(
                                    super::super::highlight_slot_color(slot as u8, palette),
                                );
                                if ui
                                    .selectable_label(pattern.color as usize == slot, label)
                                    .clicked()
                                {
                                    pattern.color = slot as u8;
                                    changed = true;
                                }
                            }
                        });
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut pattern.pattern)
                                .desired_width(120.0)
                                .hint_text("pattern"),
                        )
                        .changed()
                    {
                        changed = true;
                    }
                    if ui
                        .selectable_label(pattern.regex, ".*")
                        .on_hover_text("Treat as a regular expression")
                        .clicked()
                    {
                        pattern.regex = !pattern.regex;
                        changed = true;
                    }
                    if ui
                        .selectable_label(pattern.case_sensitive, "Aa")
                        .on_hover_text("Case sensitive")
                        .clicked()
                    {
                        pattern.case_sensitive = !pattern.case_sensitive;
                        changed = true;
                    }
                    if ui.small_button("✕").clicked() {
                        remove_idx = Some(idx);
                    }
                });
                // A regex the user is still typing is not an error worth
                // shouting about, but a saved broken one silently
                // highlights nothing — say so next to the field.
                if pattern.regex
                    && !pattern.pattern.is_empty()
                    && regex::Regex::new(&pattern.pattern).is_err()
                {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        "  Check this regular expression",
                    );
                }
            }
            ui.horizontal(|ui| {
                if ui.button("Add").clicked() {
                    let color = state.highlight_patterns.len() as u8
                        % super::super::HIGHLIGHT_PALETTE_NAMES.len() as u8;
                    state.highlight_patterns.push(HighlightPatternDto {
                        color,
                        ..HighlightPatternDto::default()
                    });
                    changed = true;
                }
                // The most common way to want a highlight is "the thing I
                // just typed into the search box".
                if !current.pattern.trim().is_empty()
                    && ui
                        .button("Add search text")
                        .on_hover_text("Highlight what is in the search box")
                        .clicked()
                {
                    let color = state.highlight_patterns.len() as u8
                        % super::super::HIGHLIGHT_PALETTE_NAMES.len() as u8;
                    state.highlight_patterns.push(HighlightPatternDto {
                        color,
                        ..current.clone()
                    });
                    changed = true;
                }
            });
            if let Some(idx) = remove_idx {
                state.highlight_patterns.remove(idx);
                changed = true;
            }
            if changed {
                state.touch_highlight_patterns();
            }
        });
}

/// R-8: the bookmark list — mark lines while reading, come back to them
/// later. Jumping switches to the Log view at that line.
pub(super) fn show_bookmarks(ui: &mut egui::Ui, state: &mut AppState) {
    let bookmarks: Vec<u64> = match state.active() {
        Some(file) => file.bookmarks.iter().copied().collect(),
        None => return,
    };
    egui::CollapsingHeader::new(format!("Bookmarks {}", bookmarks.len()))
        .id_salt("bookmarks_section")
        .default_open(!bookmarks.is_empty())
        .show(ui, |ui| {
            if bookmarks.is_empty() {
                ui.small("Ctrl+B bookmarks the selected line.");
                return;
            }
            let mut jump_to: Option<u64> = None;
            let mut remove: Option<u64> = None;
            egui::ScrollArea::vertical()
                .id_salt("bookmarks_scroll")
                .max_height(160.0)
                .show(ui, |ui| {
                    for line_no in &bookmarks {
                        ui.horizontal(|ui| {
                            if ui
                                .selectable_label(
                                    false,
                                    format!("Line {}", theme::format_count(*line_no)),
                                )
                                .on_hover_text("Go to this line")
                                .clicked()
                            {
                                jump_to = Some(*line_no);
                            }
                            if ui.small_button("✕").clicked() {
                                remove = Some(*line_no);
                            }
                        });
                    }
                });
            ui.horizontal(|ui| {
                if ui.button("‹ Previous").on_hover_text("Shift+F2").clicked() {
                    state.dispatch(Action::PrevBookmark);
                }
                if ui.button("Next ›").on_hover_text("F2").clicked() {
                    state.dispatch(Action::NextBookmark);
                }
                if ui.button("Clear").clicked() {
                    state.dispatch(Action::ClearBookmarks);
                }
            });
            if let Some(line_no) = jump_to {
                state.dispatch(Action::JumpToLine { line_no });
            }
            if let Some(line_no) = remove {
                state.dispatch(Action::ToggleBookmark {
                    line_no: Some(line_no),
                });
            }
        });
}

#[expect(clippy::too_many_lines, reason = "legacy")]
pub(super) fn render_filter_pipeline(
    ui: &mut egui::Ui,
    state: &mut AppState,
    rebuild_context: &mut bool,
) {
    let Some(file) = state.active_mut() else {
        return;
    };
    if file.applied_filters.is_empty() {
        return;
    }
    ui.add_space(6.0);
    theme::section_label(ui, "Filter stages");

    let mut remove_idx: Option<usize> = None;
    let mut move_up_idx: Option<usize> = None;
    let mut move_down_idx: Option<usize> = None;
    let mut select_idx: Option<usize> = None;
    let active_idx = file.active_filter_idx;

    for (idx, filter) in file.applied_filters.iter().enumerate() {
        ui.horizontal(|ui| {
            let can_up = idx > 0;
            let can_down = idx + 1 < file.applied_filters.len();
            if ui
                .add_enabled(can_up, egui::Button::new("↑").small())
                .on_hover_text("Move up")
                .clicked()
            {
                move_up_idx = Some(idx);
            }
            if ui
                .add_enabled(can_down, egui::Button::new("↓").small())
                .on_hover_text("Move down")
                .clicked()
            {
                move_down_idx = Some(idx);
            }
            let is_active = active_idx == Some(idx);
            if ui
                .selectable_label(
                    is_active,
                    format!(
                        "{}. {}",
                        idx + 1,
                        theme::shorten_middle(&filter.label, FILTER_LABEL_CHARS)
                    ),
                )
                .on_hover_text(format!("{}\nClick to highlight its matches", filter.label))
                .clicked()
            {
                select_idx = Some(idx);
            }
            if ui
                .small_button("✕")
                .on_hover_text("Remove this stage")
                .clicked()
            {
                remove_idx = Some(idx);
            }
        });
    }

    if let Some(idx) = select_idx {
        let _ = state.dispatch_command(CommandRequest::UpdateHighlight(UpdateHighlightCommand {
            active_filter_idx: Some(idx),
        }));
    }
    if let Some(idx) = move_up_idx {
        if let Some(file) = state.active_mut() {
            let old_active = file.active_filter_idx;
            file.applied_filters.swap(idx, idx - 1);
            file.active_filter_idx = match old_active {
                Some(a) if a == idx => Some(idx - 1),
                Some(a) if a == idx - 1 => Some(idx),
                other => other,
            };
            state.recompute_active_filters();
        }
        *rebuild_context = true;
    }
    if let Some(idx) = move_down_idx {
        if let Some(file) = state.active_mut() {
            let old_active = file.active_filter_idx;
            file.applied_filters.swap(idx, idx + 1);
            file.active_filter_idx = match old_active {
                Some(a) if a == idx => Some(idx + 1),
                Some(a) if a == idx + 1 => Some(idx),
                other => other,
            };
            state.recompute_active_filters();
        }
        *rebuild_context = true;
    }
    if let Some(idx) = remove_idx {
        let old_active = state.active().and_then(|f| f.active_filter_idx);
        let mut new_len = 0usize;
        if let Some(file) = state.active_mut() {
            file.applied_filters.remove(idx);
            new_len = file.applied_filters.len();
        }
        state.recompute_active_filters();
        if let Some(file) = state.active_mut() {
            file.active_filter_idx = match old_active {
                Some(a) if a == idx && !file.applied_filters.is_empty() => {
                    Some(idx.min(new_len - 1))
                }
                Some(a) if a == idx => None,
                Some(a) if a > idx => Some(a - 1),
                other => other,
            };
        }
        *rebuild_context = true;
    }
}
