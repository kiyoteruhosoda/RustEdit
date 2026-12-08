//! The grep panel: the form, the results list and painting its rows.

use super::*;

impl GrepPlugin {
    /// The folder the panel starts in: the one asked for, else the one it
    /// had, else the workspace's, else the folder of the file in front.
    pub(super) fn choose_folder(&mut self, asked: Option<PathBuf>, cx: &mut Cx<'_>) {
        if let Some(dir) = asked {
            self.folder = dir.to_string_lossy().to_string();
            return;
        }
        if !self.folder.trim().is_empty() && Path::new(self.folder.trim()).is_dir() {
            return;
        }
        let dir = self.workspace_root().or_else(|| {
            cx.document_path()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
        });
        if let Some(dir) = dir {
            self.folder = dir.to_string_lossy().to_string();
        }
    }

    #[expect(clippy::too_many_lines, clippy::excessive_nesting, reason = "legacy")]
    pub(super) fn show_form(&mut self, ui: &mut egui::Ui, cx: &mut Cx<'_>) {
        let p = desk_ui::Palette::for_ui(ui);
        let mut search = false;
        ui.add_space(4.0);
        // Right to left: the history button takes its own width first and the
        // box gets exactly what is left. Guessing the button's width made the
        // row wider than the panel, and the panel grew a little every frame.
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !self.history.is_empty() {
                    ui.menu_button(icons::CLOCK_COUNTER_CLOCKWISE, |ui| {
                        for past in self.history.clone() {
                            if ui.button(&past).clicked() {
                                self.query = past;
                                search = true;
                                ui.close();
                            }
                        }
                        ui.separator();
                        if ui.button("Clear history").clicked() {
                            self.history.clear();
                            ui.close();
                        }
                    })
                    .response
                    .on_hover_text("Recent searches");
                }
                let query = ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .hint_text("Find in files")
                        .desired_width(ui.available_width()),
                );
                if std::mem::take(&mut self.focus_query) {
                    query.request_focus();
                }
                if query.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    search = true;
                }
            });
        });
        ui.horizontal(|ui| {
            for (value, label, hover) in [
                (&mut self.options.case_sensitive, "Aa", "Match case"),
                (&mut self.options.whole_word, "Word", "Whole words only"),
                (&mut self.options.regex, ".*", "Regular expression"),
            ] {
                if ui
                    .selectable_label(*value, label)
                    .on_hover_text(hover)
                    .clicked()
                {
                    *value = !*value;
                }
            }
        });

        ui.add_space(6.0);
        ui.label(egui::RichText::new("Folder").color(p.ink_dim));
        ui.add(
            egui::TextEdit::singleline(&mut self.folder)
                .hint_text("Folder to search")
                .desired_width(f32::INFINITY),
        );
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(format!("{} Browse…", icons::FOLDER_OPEN))
                .clicked()
            {
                let mut dialog = rfd::FileDialog::new();
                if Path::new(self.folder.trim()).is_dir() {
                    dialog = dialog.set_directory(self.folder.trim());
                }
                if let Some(dir) = dialog.pick_folder() {
                    self.folder = dir.to_string_lossy().to_string();
                }
            }
            if let Some(root) = self.workspace_root()
                && ui
                    .button("Workspace")
                    .on_hover_text(root.to_string_lossy())
                    .clicked()
            {
                self.folder = root.to_string_lossy().to_string();
            }
            if let Some(dir) = cx.document_path().and_then(Path::parent)
                && ui
                    .button("This file's folder")
                    .on_hover_text(dir.to_string_lossy())
                    .clicked()
            {
                self.folder = dir.to_string_lossy().to_string();
            }
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.subfolders, "Include subfolders");
            ui.add_enabled_ui(self.subfolders, |ui| {
                ui.label("Depth");
                ui.add(
                    egui::DragValue::new(&mut self.depth)
                        .range(0..=64)
                        .custom_formatter(|v, _| {
                            if v == 0.0 {
                                "all".to_string()
                            } else {
                                format!("{v}")
                            }
                        }),
                )
                .on_hover_text("Levels below the folder to look in (0 for all)");
            });
        });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Files to include").color(p.ink_dim));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.menu_button(format!("{} ▾", icons::FUNNEL_SIMPLE), |ui| {
                    for (label, value) in PRESETS {
                        let hover = if value.is_empty() {
                            "Every file"
                        } else {
                            value
                        };
                        if ui.button(label).on_hover_text(hover).clicked() {
                            self.include = value.to_string();
                            ui.close();
                        }
                    }
                    if !self.include_history.is_empty() {
                        ui.separator();
                        for past in self.include_history.clone() {
                            if ui.button(&past).clicked() {
                                self.include = past;
                                ui.close();
                            }
                        }
                    }
                })
                .response
                .on_hover_text("Kinds of files");
            });
        });
        ui.add(
            egui::TextEdit::singleline(&mut self.include)
                .hint_text("All files  (e.g. *.rs; .md; txt)")
                .desired_width(f32::INFINITY),
        )
        .on_hover_text("Extensions (txt, .md, *.rs) or names (Cargo.*), split by ; , or spaces");
        ui.label(egui::RichText::new("Files and folders to exclude").color(p.ink_dim));
        ui.add(
            egui::TextEdit::singleline(&mut self.exclude)
                .hint_text("Nothing  (e.g. .git; target; *.min.js)")
                .desired_width(f32::INFINITY),
        )
        .on_hover_text("Names of files or folders to leave out; * and ? match any characters");
        egui::CollapsingHeader::new("More options")
            .id_salt("grep_more")
            .show(ui, |ui| {
                ui.checkbox(&mut self.skip_hidden, "Skip hidden files and folders");
                ui.horizontal(|ui| {
                    ui.label("Skip files larger than");
                    ui.add(egui::DragValue::new(&mut self.max_file_mb).range(1..=2048));
                    ui.label("MB");
                });
                ui.horizontal(|ui| {
                    ui.label("Stop after");
                    ui.add(
                        egui::DragValue::new(&mut self.max_lines)
                            .range(1..=1_000_000)
                            .speed(100),
                    );
                    ui.label("matching lines");
                });
                if ui.button("Reset filters").clicked() {
                    self.include.clear();
                    self.exclude = DEFAULT_EXCLUDE.to_string();
                    self.skip_hidden = true;
                    self.max_file_mb = 20;
                    self.max_lines = 10_000;
                    self.depth = 0;
                    self.subfolders = true;
                }
            });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if self.is_running() {
                if ui
                    .button(format!("{} Stop", icons::STOP))
                    .on_hover_text("Esc")
                    .clicked()
                {
                    self.stop();
                }
                ui.spinner();
            } else if ui
                .add(theme::primary_button(
                    ui,
                    &format!("{} Search", icons::MAGNIFYING_GLASS),
                ))
                .on_hover_text("Enter")
                .clicked()
            {
                search = true;
            }
        });
        if search {
            self.start();
        }
        if let Some(error) = &self.error {
            ui.colored_label(p.error, error);
        }
        if let Some(running) = &self.running {
            let at = running
                .at
                .strip_prefix(self.folder.trim())
                .unwrap_or(&running.at)
                .to_string_lossy()
                .to_string();
            ui.colored_label(
                p.ink_dim,
                format!(
                    "Searching… {} files, {} matches  {}",
                    theme::format_count(self.counts.searched as u64),
                    theme::format_count(self.counts.matches as u64),
                    theme::shorten_middle(&at, 40)
                ),
            );
        } else if let Some(finished) = &self.finished {
            let text = format!("{}  {:.1} s", self.summary(), finished.took.as_secs_f32());
            ui.colored_label(p.ink_dim, text);
        }
    }

    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub(super) fn show_results(&mut self, ui: &mut egui::Ui, cx: &mut Cx<'_>) {
        if self.results.is_empty() {
            if self.finished.is_some() && self.error.is_none() {
                ui.colored_label(desk_ui::Palette::for_ui(ui).ink_dim, "No matches");
            }
            return;
        }
        ui.horizontal(|ui| {
            if ui
                .add(egui::Button::new(icons::ARROWS_OUT_SIMPLE).frame(false))
                .on_hover_text("Expand all")
                .clicked()
            {
                self.results.iter_mut().for_each(|r| r.collapsed = false);
            }
            if ui
                .add(egui::Button::new(icons::ARROWS_IN_SIMPLE).frame(false))
                .on_hover_text("Collapse all")
                .clicked()
            {
                self.results.iter_mut().for_each(|r| r.collapsed = true);
            }
            if ui
                .add(egui::Button::new(icons::COPY).frame(false))
                .on_hover_text("Copy results")
                .clicked()
            {
                ui.ctx().copy_text(self.results_text());
                cx.actions.info("Results copied");
            }
            if ui
                .add(egui::Button::new(icons::FILE_TEXT).frame(false))
                .on_hover_text("Open results as text")
                .clicked()
            {
                let title = format!("Find {}", self.query);
                cx.actions.push(Action::OpenText {
                    title,
                    text: self.results_text(),
                });
            }
            if ui
                .add(egui::Button::new(icons::TRASH).frame(false))
                .on_hover_text("Clear results")
                .clicked()
            {
                self.stop();
                self.results.clear();
                self.finished = None;
                self.current = None;
                self.counts = Counts::default();
            }
            ui.label(
                egui::RichText::new("F4 / Shift+F4 to step")
                    .small()
                    .color(desk_ui::Palette::for_ui(ui).ink_dim),
            );
        });
        ui.add_space(2.0);

        let rows = self.list_rows();
        let row_height = ui.spacing().interact_size.y;
        let width = ui.available_width();
        let (all, _) = ui.allocate_exact_size(
            egui::vec2(width, row_height * rows.len() as f32),
            egui::Sense::hover(),
        );
        let row_rect = |i: usize| {
            egui::Rect::from_min_size(
                all.min + egui::vec2(0.0, row_height * i as f32),
                egui::vec2(width, row_height),
            )
        };
        if std::mem::take(&mut self.scroll_to_current)
            && let Some(at) = rows
                .iter()
                .position(|r| matches!(r, ListRow::Line(f, l) if Some((*f, *l)) == self.current))
        {
            ui.scroll_to_rect(row_rect(at), Some(egui::Align::Center));
        }
        let view = ui.clip_rect();
        let first = (((view.top() - all.top()) / row_height).floor().max(0.0)) as usize;
        let last =
            ((((view.bottom() - all.top()) / row_height).ceil()).max(0.0) as usize).min(rows.len());
        let mut toggle = None;
        for (i, row) in rows.iter().enumerate().take(last).skip(first) {
            let rect = row_rect(i);
            let response = ui.interact(
                rect,
                ui.scope_id().with(("grep_row", i)),
                egui::Sense::click(),
            );
            match *row {
                ListRow::File(f) => {
                    self.paint_file_row(ui, rect, &response, f);
                    let path = self.results[f].hits.path.clone();
                    if response.double_clicked() {
                        cx.actions.push(Action::OpenPath(path.clone()));
                    } else if response.clicked() {
                        toggle = Some(f);
                    }
                    response
                        .on_hover_text(path.to_string_lossy())
                        .context_menu(|ui| {
                            if ui.button("Open").clicked() {
                                cx.actions.push(Action::OpenPath(path.clone()));
                                ui.close();
                            }
                            if ui.button("Open in new window").clicked() {
                                cx.actions.push(Action::OpenPathInNewWindow(path.clone()));
                                ui.close();
                            }
                            if ui.button("Copy path").clicked() {
                                ui.ctx().copy_text(path.to_string_lossy().to_string());
                                ui.close();
                            }
                            if ui.button("Remove from results").clicked() {
                                toggle = None;
                                self.results[f].hits.lines.clear();
                                ui.close();
                            }
                        });
                }
                ListRow::Line(f, l) => {
                    self.paint_line_row(ui, rect, &response, f, l);
                    if response.double_clicked() {
                        self.open_result(f, l, true, cx);
                    } else if response.clicked() {
                        self.open_result(f, l, false, cx);
                    }
                    let path = self.results[f].hits.path.clone();
                    let line_no = self.results[f].hits.lines[l].line + 1;
                    let text = self.results[f].hits.lines[l].text.clone();
                    response.context_menu(|ui| {
                        if ui.button("Open").clicked() {
                            self.open_result(f, l, true, cx);
                            ui.close();
                        }
                        if ui.button("Copy line").clicked() {
                            ui.ctx().copy_text(text.clone());
                            ui.close();
                        }
                        if ui.button("Copy path and line").clicked() {
                            ui.ctx()
                                .copy_text(format!("{}:{line_no}", path.to_string_lossy()));
                            ui.close();
                        }
                    });
                }
            }
        }
        if let Some(f) = toggle {
            self.results[f].collapsed = !self.results[f].collapsed;
        }
        // A file emptied by "Remove from results" goes.
        if self.results.iter().any(|r| r.hits.lines.is_empty()) {
            self.results.retain(|r| !r.hits.lines.is_empty());
            self.current = None;
        }
    }

    pub(super) fn list_rows(&self) -> Vec<ListRow> {
        let mut rows = Vec::new();
        for (f, result) in self.results.iter().enumerate() {
            rows.push(ListRow::File(f));
            if !result.collapsed {
                rows.extend((0..result.hits.lines.len()).map(|l| ListRow::Line(f, l)));
            }
        }
        rows
    }

    pub(super) fn paint_file_row(
        &self,
        ui: &egui::Ui,
        rect: egui::Rect,
        response: &egui::Response,
        f: usize,
    ) {
        let p = desk_ui::Palette::for_ui(ui);
        let result = &self.results[f];
        if response.hovered() {
            ui.painter()
                .rect_filled(rect, 3.0, ui.visuals().widgets.hovered.weak_bg_fill);
        }
        let font = egui::TextStyle::Body.resolve(ui.style());
        let mid = rect.center().y;
        let caret = if result.collapsed {
            icons::CARET_RIGHT
        } else {
            icons::CARET_DOWN
        };
        ui.painter().text(
            egui::pos2(rect.left() + 2.0, mid),
            egui::Align2::LEFT_CENTER,
            caret,
            font.clone(),
            p.ink_dim,
        );
        let path = &result.hits.path;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let folder = path
            .parent()
            .and_then(|d| d.strip_prefix(self.folder.trim()).ok())
            .map(|d| d.to_string_lossy().to_string())
            .unwrap_or_default();
        let count = theme::format_count(result.hits.match_count() as u64);
        let mut job = egui::text::LayoutJob::default();
        let format = |color| egui::TextFormat::simple(font.clone(), color);
        job.append(&name, 0.0, format(p.ink));
        if !folder.is_empty() {
            job.append(&format!("  {folder}"), 0.0, format(p.ink_dim));
        }
        job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width() - 64.0);
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
        ui.painter().galley(
            egui::pos2(rect.left() + 18.0, mid - galley.size().y / 2.0),
            galley,
            p.ink,
        );
        ui.painter().text(
            egui::pos2(rect.right() - 4.0, mid),
            egui::Align2::RIGHT_CENTER,
            count,
            egui::TextStyle::Small.resolve(ui.style()),
            p.ink_dim,
        );
    }

    #[expect(clippy::too_many_arguments, reason = "legacy")]
    pub(super) fn paint_line_row(
        &self,
        ui: &egui::Ui,
        rect: egui::Rect,
        response: &egui::Response,
        f: usize,
        l: usize,
    ) {
        let p = desk_ui::Palette::for_ui(ui);
        let hit = &self.results[f].hits.lines[l];
        if self.current == Some((f, l)) {
            ui.painter()
                .rect_filled(rect, 3.0, p.accent.gamma_multiply(0.22));
        } else if response.hovered() {
            ui.painter()
                .rect_filled(rect, 3.0, ui.visuals().widgets.hovered.weak_bg_fill);
        }
        let mono = egui::TextStyle::Monospace.resolve(ui.style());
        let mid = rect.center().y;
        let number_right = rect.left() + 64.0;
        ui.painter().text(
            egui::pos2(number_right, mid),
            egui::Align2::RIGHT_CENTER,
            (hit.line + 1).to_string(),
            egui::TextStyle::Small.resolve(ui.style()),
            p.ink_dim,
        );
        // Leading blanks only push the match out of sight.
        let text = hit.text.as_str();
        let trimmed = text.trim_start();
        let skip = text.len() - trimmed.len();
        let mut job = egui::text::LayoutJob::default();
        let plain = egui::TextFormat::simple(mono.clone(), p.ink);
        let marked = egui::TextFormat {
            background: p.hit_fill(),
            ..egui::TextFormat::simple(mono, p.ink)
        };
        let mut at = skip;
        if hit.offset > 0 {
            job.append("…", 0.0, plain.clone());
        }
        for range in hit.ranges_in_text() {
            let (start, end) = (range.start.max(at), range.end.max(at));
            if start > at {
                job.append(&text[at..start], 0.0, plain.clone());
            }
            if end > start {
                job.append(&text[start..end], 0.0, marked.clone());
            }
            at = end;
        }
        if at < text.len() {
            job.append(&text[at..], 0.0, plain);
        }
        job.wrap = egui::text::TextWrapping::truncate_at_width(rect.right() - number_right - 12.0);
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
        ui.painter().galley(
            egui::pos2(number_right + 8.0, mid - galley.size().y / 2.0),
            galley,
            p.ink,
        );
    }
}
