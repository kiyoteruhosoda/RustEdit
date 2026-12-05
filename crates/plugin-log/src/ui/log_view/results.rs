//! The search results and DSL results lists, and applying what a row asked for.

use super::*;

impl LogView {
    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub(super) fn show_search_results(&mut self, ui: &mut egui::Ui, state: &mut AppState) {
        // DSL results take precedence when present.
        let has_dsl = state
            .active()
            .map(|f| !f.query_rows.is_empty())
            .unwrap_or(false);
        if has_dsl {
            self.show_dsl_results(ui, state);
            return;
        }

        // Build a flat (line_no, is_match, content) list from either the
        // context-expanded result or the plain match list. This keeps the
        // renderer simple — no per-block headers, no extra "lines X-Y"
        // separators that read like duplicate line numbers.
        //
        // The list is cached per content revision (item 13): rebuilding it
        // with a String clone per result EVERY frame made scrolling
        // collapse beyond ~100k results (S-3).
        let Some(cache_store) = self.cache_store_mut(state) else {
            return;
        };
        let rows: Arc<Vec<ResultRow>> = match state.active() {
            Some(file) => cache_store.results_rows(results_rows_key(file), || {
                if let Some(ex) = &file.search_context {
                    ex.blocks
                        .iter()
                        .flat_map(|b| b.lines.iter())
                        .map(|l| (l.line_number(), l.is_match, l.content.clone()))
                        .collect()
                } else {
                    file.search_matches
                        .iter()
                        .map(|m| (m.line_number(), true, m.line_content.clone()))
                        .collect()
                }
            }),
            None => return,
        };
        if rows.is_empty() {
            let searched = state.active().is_some_and(|f| f.search_scanned > 0);
            show_note(
                ui,
                if searched {
                    "No matches."
                } else {
                    "No results yet. Search from the panel on the right."
                },
            );
            return;
        }

        let row_height = super::super::monospace_row_height(ui);
        ui.spacing_mut().item_spacing.y = 0.0;
        let config = state.render_config.clone();
        let total = rows.len();
        let digits = gutter_digits(
            state
                .active()
                .map(|f| f.domain.log_file.total_lines())
                .unwrap_or(0),
        );
        let selected = state.active().and_then(|f| f.ui.selected_line);
        // Compile the active filter ONCE per frame — `FilterStage`'s
        // convenience methods rebuild the regex per call, i.e. per visible
        // row (S-5).
        let active_filter: Option<rust_log_view::domain::filter_pipeline::CompiledFilter> =
            state.active().and_then(|f| {
                f.active_filter_idx
                    .and_then(|idx| f.applied_filters.get(idx))
                    .map(|af| af.stage.compile())
            });

        // The standing highlight patterns apply here too — the results view
        // is where most reading happens (R-8).
        let highlights: CompiledHighlights = self.compiled_highlights(state);
        let bookmarks: std::collections::BTreeSet<u64> = state
            .active()
            .map(|f| f.bookmarks.clone())
            .unwrap_or_default();

        let started = Instant::now();
        let mut jump_to: Option<u64> = None;
        let mut detail_to: Option<(u64, String)> = None;
        let mut copy_text: Option<String> = None;
        let mut bookmark_line_no: Option<u64> = None;

        egui::ScrollArea::both()
            .id_salt("search_results_scroll")
            .auto_shrink(false)
            .show_rows(ui, row_height, total, |ui, row_range| {
                for idx in row_range {
                    let (line_no, is_match, content) = &rows[idx];
                    let plain = content.clone();
                    let is_selected = selected == Some(*line_no);

                    // Build a LayoutJob: with per-word highlight when a filter
                    // is active, or plain rendering otherwise. The active-filter
                    // case routes through the presentation layer so the same
                    // `TokenKind::SearchMatch` → background mapping applies as
                    // in the LogView, keeping a single hand-off contract.
                    let job = if active_filter.is_some() || !highlights.is_empty() {
                        let ranges = active_filter
                            .as_ref()
                            .map(|kind| kind.find_match_ranges(content))
                            .unwrap_or_default();
                        let presenter =
                            build_line_presenter(ranges.to_vec(), Arc::clone(&highlights));
                        let tokens: Vec<VisualToken> = presenter
                            .present_tokens(content)
                            .into_iter()
                            .filter(|t| {
                                !matches!(t.token_kind, super::super::presentation::TokenKind::Text)
                            })
                            .collect();
                        let specs = super::super::tokens_to_highlight_specs(&tokens, false);
                        super::super::spans_to_layout_job_layered(
                            content,
                            &specs,
                            &config,
                            super::super::BadgeRenderContext {
                                view: state.view_settings,
                                is_focused_line: is_selected,
                            },
                            ui.ctx(),
                        )
                    } else {
                        let spans = render_line(content, &config);
                        super::super::spans_to_layout_job_with_badge_context(
                            &spans,
                            super::super::BadgeRenderContext {
                                view: state.view_settings,
                                is_focused_line: is_selected,
                            },
                            ui.ctx(),
                        )
                    };

                    // Bands follow the row, not the line number: results skip
                    // lines, and a band tied to the number would flicker.
                    show_row(
                        ui,
                        row_height,
                        false,
                        band_of(idx as u64 + 1),
                        is_selected,
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            let gutter = GutterView::show(
                                ui,
                                GutterRow {
                                    line_no: *line_no,
                                    hit: if *is_match {
                                        HitState::Hit
                                    } else {
                                        HitState::None
                                    },
                                    selected: is_selected,
                                    bookmarked: bookmarks.contains(line_no),
                                },
                                digits,
                                row_height,
                            );
                            if gutter.line_clicked {
                                jump_to = Some(*line_no);
                            }
                            if gutter.bookmark_toggled {
                                bookmark_line_no = Some(*line_no);
                            }
                            let resp =
                                ui.add(egui::Label::new(job).wrap_mode(egui::TextWrapMode::Extend));
                            attach_context_menu(
                                &resp,
                                *line_no,
                                content,
                                &plain,
                                &mut detail_to,
                                &mut copy_text,
                                &mut bookmark_line_no,
                            );
                        },
                    );
                }
            });

        let elapsed = started.elapsed().as_secs_f32() * 1000.0;
        if elapsed > SEARCH_LATENCY_TARGET_MS {
            state.debug_log.warn(format!(
                "[LatencyRegression][SearchRender] {:.1}ms > {:.1}ms",
                elapsed, SEARCH_LATENCY_TARGET_MS
            ));
        }
        if let Some(line) = jump_to
            && let Some(max_line) = state.active().map(|f| f.domain.log_file.total_lines())
        {
            let command = JumpCommand {
                raw_input: line.to_string(),
                max_line,
            };
            // dispatch_command applies CommandEffect::JumpToLine for us,
            // so we only need to forward the request.
            let _ = state.dispatch_command(CommandRequest::Jump(command));
        }
        if let Some(ln) = bookmark_line_no {
            state.dispatch(crate::app::Action::ToggleBookmark { line_no: Some(ln) });
        }
        if let Some((ln, c)) = detail_to {
            state.detail_window = Some((ln, c));
        }
        if let Some(text) = copy_text {
            ui.ctx().copy_text(text);
        }
    }

    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub(super) fn show_dsl_results(&mut self, ui: &mut egui::Ui, state: &mut AppState) {
        use rust_log_view::types::QueryValue;

        let (columns, rows): (Vec<String>, Vec<(u64, Vec<QueryValue>)>) = match state.active() {
            Some(file) => (
                file.query_columns.clone(),
                file.query_rows
                    .iter()
                    .map(|r| (r.line_number(), r.values.clone()))
                    .collect(),
            ),
            None => return,
        };

        let row_height = super::super::monospace_row_height(ui);
        let total = rows.len();
        let p = Palette::for_ui(ui);

        let col_widths: Vec<f32> = columns
            .iter()
            .map(|c| match c.as_str() {
                "lineNo" | "offset" | "byteLength" => 100.0,
                "raw" => 800.0,
                _ => 140.0,
            })
            .collect();

        let mut jump_to: Option<u64> = None;

        egui::ScrollArea::both()
            .id_salt("dsl_results_scroll")
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    for (col, &w) in columns.iter().zip(col_widths.iter()) {
                        ui.add_sized(
                            [w, row_height],
                            egui::Label::new(egui::RichText::new(col).monospace().color(p.ink_dim)),
                        );
                    }
                });
                ui.separator();

                egui::ScrollArea::vertical()
                    .id_salt("dsl_rows_scroll")
                    .auto_shrink(false)
                    .show_rows(ui, row_height, total, |ui, row_range| {
                        for idx in row_range {
                            let (line_no, values) = &rows[idx];
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                if ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new(format!("{:>8}", line_no))
                                                .monospace()
                                                .color(p.ink_dim),
                                        )
                                        .frame(false),
                                    )
                                    .on_hover_text("Go to this line in the log")
                                    .clicked()
                                {
                                    jump_to = Some(*line_no);
                                }
                                for (val, &w) in values.iter().zip(col_widths.iter()) {
                                    let (text, color) = format_query_value(val, p);
                                    ui.add_sized(
                                        [w, row_height],
                                        egui::Label::new(
                                            egui::RichText::new(text).monospace().color(color),
                                        )
                                        .truncate(),
                                    );
                                }
                            });
                        }
                    });
            });

        if let Some(line) = jump_to
            && let Some(max_line) = state.active().map(|f| f.domain.log_file.total_lines())
        {
            let command = JumpCommand {
                raw_input: line.to_string(),
                max_line,
            };
            // dispatch_command applies CommandEffect::JumpToLine for us,
            // so we only need to forward the request.
            let _ = state.dispatch_command(CommandRequest::Jump(command));
        }
    }

    #[expect(clippy::too_many_arguments, reason = "legacy")]
    pub(super) fn apply_row_actions(
        &mut self,
        state: &mut AppState,
        ctx: &egui::Context,
        clicked_line: Option<u64>,
        detail_to: Option<(u64, String)>,
        copy_text: Option<String>,
        bookmark_line: Option<u64>,
    ) {
        if let Some(ln) = clicked_line
            && let Some(file) = state.active_mut()
        {
            file.ui.selected_line = Some(ln);
        }
        if let Some(ln) = bookmark_line {
            state.dispatch(crate::app::Action::ToggleBookmark { line_no: Some(ln) });
        }
        if let Some((ln, c)) = detail_to {
            state.detail_window = Some((ln, c));
        }
        if let Some(text) = copy_text {
            ctx.copy_text(text);
        }
    }
}
