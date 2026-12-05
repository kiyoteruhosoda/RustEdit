//! Rendering the log lines, unwrapped and wrapped.

use super::*;

impl LogView {
    /// Single-ScrollArea NoWrap render. Line numbers scroll together with
    /// content (no split-pane). The selected row gets an amber border so
    /// it stands out.
    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub(super) fn render_nowrap(&mut self, ui: &mut egui::Ui, state: &mut AppState) {
        let Some(total) = state
            .active()
            .map(|f| f.domain.log_file.total_lines() as usize)
        else {
            return;
        };
        if total == 0 {
            show_note(ui, "This file is empty.");
            return;
        }
        let row_height = super::super::monospace_row_height(ui);
        let config = state.render_config.clone();
        let scroll_to = state.active().and_then(|f| f.ui.scroll_to_line);
        let highlights: CompiledHighlights = self.compiled_highlights(state);
        let highlight_generation = state.highlight_signature();

        let mut clicked_line_no: Option<u64> = None;
        let mut bookmark_line_no: Option<u64> = None;
        let mut detail_to: Option<(u64, String)> = None;
        let mut copy_text: Option<String> = None;
        let mut visible: Option<std::ops::Range<usize>> = None;
        let digits = gutter_digits(total as u64);
        let rail_target = self.rail_target.take();
        let viewport_height = ui.available_height();

        let started = Instant::now();
        let mut rendered_target_line: Option<u64> = None;
        let Some(cache_store) = self.cache_store_mut(state) else {
            return;
        };
        if let Some(file) = state.active() {
            cache_store.set_line_revision(line_rev_key(file, &config));
            cache_store.set_highlight_revision(highlight_rev_key(
                file,
                &config,
                highlight_generation,
            ));
        }
        let scroll_strategy = JumpScroll {
            row_height,
            rail_target,
            viewport_height,
        };
        scroll_strategy
            .build_scroll_area(
                egui::ScrollArea::both()
                    .id_salt("log_view_scroll_nowrap")
                    .auto_shrink(false),
                scroll_to,
            )
            .show_rows(ui, row_height, total, |ui, row_range| {
                visible = Some(row_range.clone());
                let visible_range = VisibleRangeCalculator::from_row_range(row_range);
                let viewport = LogViewport::new(visible_range);
                let Some(file) = state.active() else {
                    return;
                };
                for vm in viewport.build_line_vms(file, &config, cache_store, &highlights) {
                    let row = show_row(
                        ui,
                        row_height,
                        false,
                        band_of(vm.line_no),
                        vm.is_selected,
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            let gutter = GutterView::show(ui, vm.gutter_row(), digits, row_height);
                            if gutter.line_clicked {
                                clicked_line_no = Some(vm.line_no);
                            }
                            if gutter.bookmark_toggled {
                                bookmark_line_no = Some(vm.line_no);
                            }
                            let resp = render_selectable_line(
                                ui,
                                vm.spans.as_ref(),
                                &vm.content,
                                &vm.tokens,
                                vm.is_current_match,
                                &config,
                                state.view_settings,
                                vm.is_selected,
                                false,
                            );
                            if resp.clicked() {
                                clicked_line_no = Some(vm.line_no);
                            }
                            attach_context_menu(
                                &resp,
                                vm.line_no,
                                &vm.content,
                                &vm.plain,
                                &mut detail_to,
                                &mut copy_text,
                                &mut bookmark_line_no,
                            );
                        },
                    );
                    if scroll_to == Some(vm.line_no) {
                        rendered_target_line = Some(vm.line_no);
                        row.scroll_to_me(Some(egui::Align::Center));
                    }
                }
            });

        self.last_visible = visible;
        scroll_strategy.resolve_after_render(state, scroll_to, rendered_target_line);
        let elapsed = started.elapsed().as_secs_f32() * 1000.0;
        if elapsed > SCROLL_LATENCY_TARGET_MS {
            state.debug_log.warn(format!(
                "[LatencyRegression][Scroll] {:.1}ms > {:.1}ms",
                elapsed, SCROLL_LATENCY_TARGET_MS
            ));
        }
        self.apply_row_actions(
            state,
            ui.ctx(),
            clicked_line_no,
            detail_to,
            copy_text,
            bookmark_line_no,
        );
    }

    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub(super) fn render_wrapped(&mut self, ui: &mut egui::Ui, state: &mut AppState) {
        let Some(total) = state
            .active()
            .map(|f| f.domain.log_file.total_lines() as usize)
        else {
            return;
        };
        if total == 0 {
            show_note(ui, "This file is empty.");
            return;
        }
        let config = state.render_config.clone();
        let scroll_to = state.active().and_then(|f| f.ui.scroll_to_line);
        let highlights: CompiledHighlights = self.compiled_highlights(state);
        let highlight_generation = state.highlight_signature();
        // R-8: a fixed wrap column count keeps long lines readable instead
        // of letting them run to the width of a maximized window. 0 means
        // "wrap at the panel edge" (the previous behaviour).
        let wrap_width = wrap_width_points(ui, state.appearance.wrap_columns);

        let mut clicked_line_no: Option<u64> = None;
        let mut bookmark_line_no: Option<u64> = None;
        let mut detail_to: Option<(u64, String)> = None;
        let mut copy_text: Option<String> = None;

        let started = Instant::now();
        let mut rendered_target_line: Option<u64> = None;
        let mut visible: Option<std::ops::Range<usize>> = None;
        let single_row_height = super::super::monospace_row_height(ui);
        let digits = gutter_digits(total as u64);
        let rail_target = self.rail_target.take();
        let viewport_height = ui.available_height();
        let Some(cache_store) = self.cache_store_mut(state) else {
            return;
        };
        if let Some(file) = state.active() {
            cache_store.set_line_revision(line_rev_key(file, &config));
            cache_store.set_highlight_revision(highlight_rev_key(
                file,
                &config,
                highlight_generation,
            ));
        }
        // P0-3 permanent fix: virtualize. Off-screen rows become spacers
        // sized with a measured row-height estimate, so each frame builds
        // only the visible rows (plus overscan) — Wrapped no longer walks
        // all N lines per frame and works on multi-million-line files. The
        // estimate makes far-scroll positions approximate; the estimate
        // adapts as rows are measured.
        let est = cache_store
            .wrapped_row_height_est
            .unwrap_or(single_row_height)
            .max(1.0);
        let scroll_strategy = JumpScroll {
            row_height: est,
            rail_target,
            viewport_height,
        };
        scroll_strategy
            .build_scroll_area(
                egui::ScrollArea::vertical()
                    .id_salt("log_view_scroll_wrapped")
                    .auto_shrink(false),
                scroll_to,
            )
            .show_viewport(ui, |ui, viewport| {
                let file = match state.active() {
                    Some(f) => f,
                    None => return,
                };
                let total = total as u64;
                // Viewport coordinates are content-local; capture the
                // content origin BEFORE the top spacer so cursor positions
                // can be compared against `viewport`.
                let content_origin = ui.cursor().top();
                let first_visible = ((viewport.min.y / est).floor().max(0.0) as u64 + 1).min(total);
                let first_line = first_visible.saturating_sub(WRAPPED_OVERSCAN_ROWS).max(1);
                ui.add_space((first_line - 1) as f32 * est);

                let bottom_limit = viewport.max.y + WRAPPED_OVERSCAN_ROWS as f32 * est;
                let rows_top = ui.cursor().top();
                let mut line_no = first_line;
                while line_no <= total {
                    if ui.cursor().top() - content_origin > bottom_limit {
                        break;
                    }
                    let vm = build_row_vm(file, &config, cache_store, line_no, &highlights);
                    let row = show_row(
                        ui,
                        single_row_height,
                        true,
                        band_of(vm.line_no),
                        vm.is_selected,
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            let gutter =
                                GutterView::show(ui, vm.gutter_row(), digits, single_row_height);
                            if gutter.line_clicked {
                                clicked_line_no = Some(vm.line_no);
                            }
                            if gutter.bookmark_toggled {
                                bookmark_line_no = Some(vm.line_no);
                            }
                            // R-8: cap the TEXT column, not the row: the gutter
                            // has already taken its share of the width. Wrapped
                            // rows hang under the text, not under the number.
                            let text_width = wrap_width
                                .unwrap_or(f32::INFINITY)
                                .min(ui.available_width().max(1.0));
                            let resp = ui
                                .allocate_ui(egui::vec2(text_width, single_row_height), |ui| {
                                    render_selectable_line(
                                        ui,
                                        vm.spans.as_ref(),
                                        &vm.content,
                                        &vm.tokens,
                                        vm.is_current_match,
                                        &config,
                                        state.view_settings,
                                        vm.is_selected,
                                        true,
                                    )
                                })
                                .inner;
                            if resp.clicked() {
                                clicked_line_no = Some(vm.line_no);
                            }
                            attach_context_menu(
                                &resp,
                                vm.line_no,
                                &vm.content,
                                &vm.plain,
                                &mut detail_to,
                                &mut copy_text,
                                &mut bookmark_line_no,
                            );
                        },
                    );

                    if scroll_to == Some(vm.line_no) {
                        rendered_target_line = Some(vm.line_no);
                        row.scroll_to_me(Some(egui::Align::Center));
                    }
                    line_no += 1;
                }

                // Fold this frame's real row heights into the estimate,
                // directly on the already-resolved cache store.
                let rows_rendered = line_no - first_line;
                if rows_rendered > 0 {
                    let avg = (ui.cursor().top() - rows_top) / rows_rendered as f32;
                    if avg.is_finite() && avg >= 1.0 {
                        cache_store.wrapped_row_height_est =
                            Some(est * WRAPPED_EST_SMOOTHING + avg * (1.0 - WRAPPED_EST_SMOOTHING));
                    }
                }

                // `line_no` is one past the last rendered line, so it is
                // already the exclusive end of the visible range.
                visible = Some((first_visible - 1) as usize..(line_no - 1) as usize);

                // Trailing spacer stands in for every row below the window,
                // keeping the scrollbar proportional to the whole file.
                let remaining = total - (line_no - 1);
                ui.add_space(remaining as f32 * est);
            });

        self.last_visible = visible;
        scroll_strategy.resolve_after_render(state, scroll_to, rendered_target_line);
        let elapsed = started.elapsed().as_secs_f32() * 1000.0;
        if elapsed > SCROLL_LATENCY_TARGET_MS {
            state.debug_log.warn(format!(
                "[LatencyRegression][Scroll] {:.1}ms > {:.1}ms",
                elapsed, SCROLL_LATENCY_TARGET_MS
            ));
        }
        self.apply_row_actions(
            state,
            ui.ctx(),
            clicked_line_no,
            detail_to,
            copy_text,
            bookmark_line_no,
        );
    }
}
