//! One log in a tab.

use std::any::Any;
use std::path::{Path, PathBuf};

use desk_shell::{Action as ShellAction, Actions, DocumentView, NoticeLevel};
use eframe::egui;
use rust_log_view::application::{CommandRequest, ReopenWithEncodingCommand};
use rust_log_view::types::FileEncoding;

use crate::app::{Action, ActiveView, AppState, UiNoticeLevel, ViewMode};
use crate::shared::SharedLog;
use crate::ui::debug_window::DebugWindow;
use crate::ui::file_panel::FilePanel;
use crate::ui::log_view::LogView;
use crate::ui::search_panel::LogSelectionPolicyView;
use crate::ui::status_bar::StatusBar;

/// How often an idle log tab wakes to see whether its file has grown.
const FILE_CHANGE_POLL: std::time::Duration = std::time::Duration::from_millis(500);

pub struct LogDocument {
    pub state: AppState,
    pub search_panel: LogSelectionPolicyView,
    log_view: LogView,
    file_panel: FilePanel,
    debug_window: DebugWindow,
    shared: SharedLog,
    /// What was asked to open: a log, or a `.rlvp` project naming one.
    source: PathBuf,
    started: bool,
    highlight_revision: u64,
}

pub fn is_project(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("rlvp"))
}

impl LogDocument {
    pub fn new(source: PathBuf, shared: SharedLog) -> Self {
        let mut search_panel = LogSelectionPolicyView::new();
        {
            let prefs = shared.borrow();
            search_panel.export_format = prefs.export_format;
            search_panel.export_encoding = prefs.export_encoding;
            search_panel.search_history = prefs.search_history.clone();
        }
        Self {
            state: AppState::new(),
            search_panel,
            log_view: LogView::new(),
            file_panel: FilePanel::new(),
            debug_window: DebugWindow::new(),
            shared,
            source,
            started: false,
            highlight_revision: u64::MAX,
        }
    }

    /// Workers need a repaint handle from their very first message, so the
    /// open waits for the first frame, which is the first time there is one.
    fn start(&mut self, ctx: &egui::Context) {
        if self.started {
            return;
        }
        self.started = true;
        self.state.repaint = crate::app::UiWaker::for_context(ctx.clone());
        self.pull_prefs();
        let encoding = self.shared.borrow().default_encoding;
        if is_project(&self.source) {
            if let Some(doc) = self.state.open_project(self.source.clone(), encoding) {
                // Oldest first, so the project's newest search ends up in front.
                for entry in doc.search_history.into_iter().rev() {
                    rust_log_view::infra::settings::remember_search_in(
                        &mut self.search_panel.search_history,
                        entry,
                    );
                }
            }
        } else {
            self.state.request_open_file(self.source.clone(), encoding);
        }
    }

    /// Settings changed elsewhere reach this tab here.
    fn pull_prefs(&mut self) {
        let prefs = self.shared.borrow();
        self.state.render_config = prefs.view.render_config.clone();
        self.state.view_settings = prefs.view.view_settings;
        self.state.line_display_mode = prefs.view.line_display_mode;
        self.state.appearance = prefs.view.appearance;
        if self.highlight_revision != prefs.highlight_revision {
            self.highlight_revision = prefs.highlight_revision;
            self.state.highlight_patterns = prefs.highlight_patterns.clone();
            drop(prefs);
            self.state.touch_highlight_patterns();
        }
    }

    /// What this tab changed goes back for the others and for the next run.
    fn push_prefs(&mut self) {
        let mut prefs = self.shared.borrow_mut();
        prefs.export_format = self.search_panel.export_format;
        prefs.export_encoding = self.search_panel.export_encoding;
        if prefs.search_history != self.search_panel.search_history {
            prefs.search_history = self.search_panel.search_history.clone();
        }
        if prefs.highlight_patterns != self.state.highlight_patterns {
            prefs.highlight_patterns = self.state.highlight_patterns.clone();
            prefs.highlight_revision = prefs.highlight_revision.wrapping_add(1);
            self.highlight_revision = prefs.highlight_revision;
        }
    }

    fn forward_notice(&mut self, actions: &mut Actions) {
        if let Some(notice) = self.state.ui_notice.take() {
            let level = match notice.level {
                UiNoticeLevel::Info => NoticeLevel::Info,
                UiNoticeLevel::Error => NoticeLevel::Error,
            };
            actions.push(ShellAction::Notify(level, notice.message));
        }
    }

    /// The search panel, drawn in the shell's side panel.
    pub fn show_search_panel(&mut self, ui: &mut egui::Ui, actions: &mut Actions) {
        self.search_panel.show(ui, &mut self.state);
        self.push_prefs();
        self.forward_notice(actions);
    }

    pub fn execute(&mut self, id: &str, actions: &mut Actions) {
        match id {
            "view.log" => self.state.dispatch(Action::SwitchViewMode {
                mode: ViewMode::Log,
            }),
            "view.search" => self.state.dispatch(Action::SwitchViewMode {
                mode: ViewMode::Search,
            }),
            "view.table" => self.state.dispatch(Action::SwitchViewMode {
                mode: ViewMode::Table,
            }),
            "search.focus" => {
                self.search_panel.request_focus();
                actions.push(ShellAction::ShowPanel(crate::plugin::ID));
            }
            "search.next" => self.state.dispatch(Action::FindNext),
            "search.prev" => self.state.dispatch(Action::FindPrev),
            "search.cancel" => self.state.dispatch(Action::CancelRunning),
            "find.next_hidden_bytes" => self.state.dispatch(Action::JumpToNextHiddenByteLine),
            "filter.undo" => {
                let result = self.state.dispatch_command(CommandRequest::UndoFilter(
                    rust_log_view::application::UndoFilterCommand,
                ));
                if let Err(err) = result {
                    self.state.debug_log.error(format!("{err:?}"));
                }
            }
            "filter.apply" => self.search_panel.run_search(&mut self.state),
            "dsl.execute" => self.search_panel.run_dsl(&mut self.state),
            "log.jump" => self.file_panel.open_jump_dialog(),
            "bookmark.toggle" => self
                .state
                .dispatch(Action::ToggleBookmark { line_no: None }),
            "bookmark.next" => self.state.dispatch(Action::NextBookmark),
            "bookmark.prev" => self.state.dispatch(Action::PrevBookmark),
            "bookmark.clear" => self.state.dispatch(Action::ClearBookmarks),
            "project.save" => self.save_project_dialog(),
            "file.follow_tail" => self.state.toggle_follow_tail(),
            "file.reopen_encoding" => {
                let selected_encoding = self
                    .state
                    .active()
                    .map(|file| file.ui.selected_encoding)
                    .unwrap_or(FileEncoding::Utf8);
                let result = self
                    .state
                    .dispatch_command(CommandRequest::ReopenWithEncoding(
                        ReopenWithEncodingCommand { selected_encoding },
                    ));
                if let Err(err) = result {
                    self.state.debug_log.error(format!("{err:?}"));
                }
            }
            "log.debug_window" => self.state.show_debug_window = !self.state.show_debug_window,
            other => self
                .state
                .debug_log
                .warn(format!("Unknown command: {other}")),
        }
        self.forward_notice(actions);
    }

    fn save_project_dialog(&mut self) {
        if self.state.active().is_none() {
            self.state.notify_error("Save project: no file is open");
            return;
        }
        let suggested = self
            .state
            .active()
            .and_then(|f| f.domain.log_file.path.file_stem().map(|s| s.to_owned()))
            .map(|s| format!("{}.rlvp", s.to_string_lossy()))
            .unwrap_or_else(|| "session.rlvp".to_string());
        let Some(path) = rfd::FileDialog::new()
            .add_filter("RustLogView project", &["rlvp"])
            .set_file_name(suggested)
            .save_file()
        else {
            return;
        };
        let doc = self
            .state
            .project_document(self.search_panel.search_history.clone());
        match doc.save(&path) {
            Ok(()) => self
                .state
                .notify_info(format!("Project saved: {}", path.display())),
            Err(e) => self.state.notify_error(format!("Project save error: {e}")),
        }
    }

    /// Commands bound to a key. These cannot be left to the shell, which fires
    /// chords anywhere: a plain `G` has to reach the search box as a letter.
    fn handle_shortcuts(&mut self, ctx: &egui::Context, actions: &mut Actions) {
        // F3 is not in the registry: it works in the search box too, where a
        // plain G cannot.
        let (next, prev) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::F3) && !i.modifiers.shift,
                i.key_pressed(egui::Key::F3) && i.modifiers.shift,
            )
        });
        if next {
            self.state.dispatch(Action::FindNext);
        }
        if prev {
            self.state.dispatch(Action::FindPrev);
        }
        let Some(cmd) = crate::ui::command_registry::shortcut_fired(ctx) else {
            return;
        };
        if ctx.wants_keyboard_input()
            && !crate::ui::command_registry::allowed_during_text_input(cmd)
        {
            return;
        }
        self.execute(cmd.id, actions);
    }

    fn show_debug_viewport(&mut self, ctx: &egui::Context) {
        if !self.state.show_debug_window {
            return;
        }
        let viewport_id = egui::ViewportId::from_hash_of("debug_viewport");
        let mut close_requested = false;
        let debug_window = &self.debug_window;
        let state = &self.state;
        ctx.show_viewport_immediate(
            viewport_id,
            egui::ViewportBuilder::default()
                .with_title("RustLogView Debug")
                .with_inner_size([700.0, 560.0]),
            |ctx, _class| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    debug_window.show_contents(ui, state);
                });
                if ctx.input(|i| i.viewport().close_requested()) {
                    close_requested = true;
                }
            },
        );
        if close_requested {
            self.state.show_debug_window = false;
        }
    }
}

impl DocumentView for LogDocument {
    fn title(&self) -> String {
        self.path()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default()
    }

    fn path(&self) -> Option<&Path> {
        match self.state.active() {
            Some(file) => Some(file.domain.log_file.path.as_path()),
            None => Some(self.source.as_path()),
        }
    }

    fn reload(&mut self) -> Result<(), String> {
        self.state.reload_active();
        Ok(())
    }

    fn poll(&mut self, ctx: &egui::Context, actions: &mut Actions) {
        self.start(ctx);
        self.pull_prefs();
        self.state.poll_background();
        self.forward_notice(actions);

        if self.state.any_indexing()
            || self.state.any_search_running()
            || self.state.any_query_running()
            || self.state.any_reloading()
        {
            ctx.request_repaint();
        } else if !self.state.open_files.is_empty() {
            // Follow mode and "changed on disk" both come from a metadata poll
            // inside `poll_background`, so an idle tab has to be woken for it.
            ctx.request_repaint_after(FILE_CHANGE_POLL);
        }
    }

    fn show(&mut self, ui: &mut egui::Ui, _take_focus: bool, actions: &mut Actions) {
        let ctx = ui.ctx().clone();
        // Again here, not only in `poll`: a menu toggle runs between the two.
        self.pull_prefs();
        self.handle_shortcuts(&ctx, actions);

        if self.state.active().is_some() {
            egui::TopBottomPanel::top(ui.id().with("log_view_bar")).show_inside(ui, |ui| {
                crate::ui::chrome::view_bar(ui, &mut self.state, &mut self.file_panel, actions);
            });
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show_inside(ui, |ui| match self.state.active().map(|f| f.ui.view) {
                None => show_opening(ui, &self.state),
                Some(ActiveView::LogView) | Some(ActiveView::SearchResults) => {
                    self.log_view.show(ui, &mut self.state);
                }
                Some(ActiveView::Table) => crate::ui::table_panel::show(ui, &mut self.state),
            });

        self.file_panel.show_jump_dialog(&mut self.state, &ctx);
        crate::ui::schema_panel::show_schema_editor(&ctx, &mut self.state);
        crate::ui::detail_window::DetailWindow::show(&ctx, &mut self.state);
        self.show_debug_viewport(&ctx);
        self.push_prefs();
        self.forward_notice(actions);
    }

    fn status(&mut self, ui: &mut egui::Ui, _actions: &mut Actions) {
        StatusBar::show(ui, &mut self.state);
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

fn show_opening(ui: &mut egui::Ui, state: &AppState) {
    let p = desk_ui::Palette::for_ui(ui);
    let Some(pending) = state.pending_opens.first() else {
        return;
    };
    let name = pending
        .path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    ui.add_space((ui.available_height() * 0.22).max(24.0));
    ui.vertical_centered(|ui| {
        ui.set_max_width(ui.available_width().min(520.0));
        let body = ui.style().text_styles[&egui::TextStyle::Body].size;
        ui.label(
            egui::RichText::new(format!("Indexing {name}"))
                .family(egui::FontFamily::Name(
                    desk_ui::theme::DISPLAY_FAMILY.into(),
                ))
                .size(body * 1.8)
                .color(p.ink),
        );
        ui.add_space(14.0);
        ui.add(egui::ProgressBar::new(pending.progress).show_percentage());
    });
}
