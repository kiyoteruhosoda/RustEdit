//! GrepPlugin as a shell plugin: commands, panel, status and saved state.

use super::*;

impl Plugin for GrepPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: ID,
            name: "Find in files",
            description: "Ctrl+Shift+F searches every file in a folder (the workspace's by default), with filters.",
            default_enabled: true,
            required: false,
        }
    }

    fn commands(&self) -> Vec<CommandSpec> {
        let ctrl_shift = Modifiers::COMMAND.plus(Modifiers::SHIFT);
        vec![
            CommandSpec::new("grep.open", "Find in files…")
                .icon(icons::FILE_MAGNIFYING_GLASS)
                .menu("Edit")
                .shortcut(Shortcut::new(ctrl_shift, Key::F)),
            CommandSpec::new("grep.next", "Next search result")
                .menu("Edit")
                .shortcut(Shortcut::plain(Key::F4)),
            CommandSpec::new("grep.prev", "Previous search result")
                .menu("Edit")
                .shortcut(Shortcut::new(Modifiers::SHIFT, Key::F4)),
        ]
    }

    fn can_run(&self, id: &str, _cx: &mut Cx<'_>) -> bool {
        match id {
            "grep.next" | "grep.prev" => !self.results.is_empty(),
            _ => true,
        }
    }

    fn run_command(&mut self, id: &str, cx: &mut Cx<'_>) {
        match id {
            "grep.open" => {
                let asked = self.shared.borrow_mut().grep_folder.take();
                // A word selected in the text is what people want to find.
                if asked.is_none()
                    && let Some(doc) = cx.document::<TextDocument>()
                    && let Some(selected) = doc.view().selected_text()
                    && !selected.is_empty()
                    && !selected.contains(['\n', '\r'])
                {
                    self.query = selected;
                }
                self.choose_folder(asked, cx);
                self.focus_query = true;
                cx.actions.push(Action::ShowPanel(ID));
            }
            "grep.next" => self.step(false, cx),
            "grep.prev" => self.step(true, cx),
            _ => {}
        }
    }

    fn on_disable(&mut self, _cx: &mut Cx<'_>) {
        self.stop();
    }

    fn on_shutdown(&mut self, _docs: &mut [Box<dyn desk_shell::DocumentView>]) {
        self.stop();
    }

    fn on_frame(&mut self, ctx: &egui::Context, cx: &mut Cx<'_>) {
        self.poll();
        if self.is_running() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        if self.pending.is_some() {
            self.select_pending(cx);
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    fn panel_title(&self) -> Option<&str> {
        Some("Find in files")
    }

    fn show_panel(&mut self, ui: &mut egui::Ui, cx: &mut Cx<'_>) {
        self.show_form(ui, cx);
        ui.separator();
        self.show_results(ui, cx);
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            if self.is_running() {
                self.stop();
            } else {
                cx.actions.push(Action::HidePanel);
            }
        }
    }

    fn status_text(&mut self, _cx: &mut Cx<'_>) -> Option<String> {
        self.running.as_ref().map(|_| {
            format!(
                "Finding in files… {}",
                theme::format_count(self.counts.searched as u64)
            )
        })
    }

    fn status_busy(&self) -> bool {
        self.is_running()
    }

    fn save_state(&self) -> Option<serde_json::Value> {
        Some(json!({
            "query": self.query,
            "case_sensitive": self.options.case_sensitive,
            "whole_word": self.options.whole_word,
            "regex": self.options.regex,
            "folder": self.folder,
            "subfolders": self.subfolders,
            "depth": self.depth,
            "include": self.include,
            "exclude": self.exclude,
            "skip_hidden": self.skip_hidden,
            "max_file_mb": self.max_file_mb,
            "max_lines": self.max_lines,
            "history": self.history,
            "include_history": self.include_history,
        }))
    }

    fn load_state(&mut self, state: &serde_json::Value) {
        let text = |key: &str| state.get(key).and_then(|v| v.as_str()).map(str::to_string);
        let flag = |key: &str| state.get(key).and_then(|v| v.as_bool());
        let number = |key: &str| {
            state
                .get(key)
                .and_then(|v| v.as_u64())
                .and_then(|v| u32::try_from(v).ok())
        };
        let list = |key: &str| -> Vec<String> {
            state
                .get(key)
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .take(HISTORY)
                        .collect()
                })
                .unwrap_or_default()
        };
        if let Some(v) = text("query") {
            self.query = v;
        }
        if let Some(v) = text("folder") {
            self.folder = v;
        }
        if let Some(v) = text("include") {
            self.include = v;
        }
        if let Some(v) = text("exclude") {
            self.exclude = v;
        }
        self.options.case_sensitive = flag("case_sensitive").unwrap_or(false);
        self.options.whole_word = flag("whole_word").unwrap_or(false);
        self.options.regex = flag("regex").unwrap_or(false);
        self.subfolders = flag("subfolders").unwrap_or(true);
        self.skip_hidden = flag("skip_hidden").unwrap_or(true);
        if let Some(v) = number("depth") {
            self.depth = v.min(64);
        }
        if let Some(v) = number("max_file_mb") {
            self.max_file_mb = v.clamp(1, 2048);
        }
        if let Some(v) = number("max_lines") {
            self.max_lines = v.clamp(1, 1_000_000);
        }
        self.history = list("history");
        self.include_history = list("include_history");
    }
}
