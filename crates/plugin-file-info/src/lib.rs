//! File ▸ Properties: the active tab's file, as the file system describes it.
//!
//! The window follows the active tab: switching tabs or saving under a new
//! name shows that file's facts. It works for every kind of document, since
//! all it needs is the tab's path.

// Test code is outside the coding rules (the rules check requires this exact list).
#![cfg_attr(
    test,
    allow(
        clippy::too_many_lines,
        clippy::excessive_nesting,
        clippy::too_many_arguments,
        clippy::fn_params_excessive_bools,
        clippy::struct_excessive_bools,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::print_stdout,
        clippy::print_stderr
    )
)]

pub mod info;

use std::path::PathBuf;

use desk_shell::{CommandSpec, Cx, Event, Plugin, PluginInfo, Shortcut};
use desk_ui::theme;
use egui::{Key, Modifiers};

pub use info::FileInfo;

const ID: &str = "file-info";
pub const SHOW: &str = "file_info.show";

/// The window's area id, for tests.
pub const WINDOW_ID: &str = "file_info.window";

/// What the window shows for the active tab.
enum Shown {
    /// The tab has no file yet.
    NoFile,
    Read(FileInfo),
    Failed {
        path: PathBuf,
        error: String,
    },
}

pub struct FileInfoPlugin {
    open: bool,
    /// The path `shown` was read for, to notice the tab's file changing.
    for_path: Option<PathBuf>,
    shown: Shown,
}

impl Default for FileInfoPlugin {
    fn default() -> Self {
        Self {
            open: false,
            for_path: None,
            shown: Shown::NoFile,
        }
    }
}

impl FileInfoPlugin {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the window is showing.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The facts on show, when the tab has a file that could be read.
    pub fn shown(&self) -> Option<&FileInfo> {
        match &self.shown {
            Shown::Read(info) => Some(info),
            _ => None,
        }
    }

    /// Read the active tab's file again.
    fn refresh(&mut self, cx: &mut Cx<'_>) {
        let path = cx.document_path().map(PathBuf::from);
        self.shown = match &path {
            None => Shown::NoFile,
            Some(path) => match FileInfo::read(path) {
                Ok(info) => Shown::Read(info),
                Err(error) => Shown::Failed {
                    path: path.clone(),
                    error,
                },
            },
        };
        self.for_path = path;
    }
}

fn row(ui: &mut egui::Ui, label: &str, value: impl Into<egui::WidgetText>) {
    ui.label(egui::RichText::new(label).weak());
    ui.add(egui::Label::new(value).selectable(true).wrap());
    ui.end_row();
}

fn time_row(ui: &mut egui::Ui, label: &str, at: Option<std::time::SystemTime>) {
    let text = at.map_or_else(|| "Not available".to_string(), info::format_time);
    row(ui, label, text);
}

fn show_info(ui: &mut egui::Ui, info: &FileInfo) {
    egui::Grid::new("file_info.grid")
        .num_columns(2)
        .spacing([16.0, 6.0])
        .striped(true)
        .show(ui, |ui| {
            row(ui, "Name", info.name());
            row(ui, "Folder", info.folder());
            row(ui, "Size", info::format_size(info.size));
            time_row(ui, "Created", info.created);
            time_row(ui, "Modified", info.modified);
            time_row(ui, "Accessed", info.accessed);
            row(
                ui,
                "Owner",
                info.owner.clone().unwrap_or_else(|| "Unknown".to_string()),
            );
            ui.label(egui::RichText::new("Modified by").weak());
            ui.label(egui::RichText::new("Not recorded").weak())
                .on_hover_text("The file system keeps who owns a file, not who last changed it.");
            ui.end_row();
            let attributes = if info.attributes.is_empty() {
                "None".to_string()
            } else {
                info.attributes.join(", ")
            };
            row(ui, "Attributes", attributes);
            if let Some(permissions) = &info.permissions {
                row(ui, "Permissions", permissions.clone());
            }
        });
}

impl Plugin for FileInfoPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: ID,
            name: "File properties",
            description: "Shows the active tab's file: size, folder, times, owner and attributes.",
            default_enabled: true,
            required: false,
        }
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![
            CommandSpec::new(SHOW, "Properties…")
                .icon(desk_ui::icons::INFO)
                .menu("File")
                .shortcut(Shortcut::new(Modifiers::ALT, Key::Enter)),
        ]
    }

    fn can_run(&self, _id: &str, cx: &mut Cx<'_>) -> bool {
        cx.document_path().is_some()
    }

    fn run_command(&mut self, _id: &str, cx: &mut Cx<'_>) {
        self.open = true;
        self.refresh(cx);
    }

    fn on_event(&mut self, event: Event, cx: &mut Cx<'_>) {
        if self.open && matches!(event, Event::ActiveDocumentChanged | Event::Saved) {
            self.refresh(cx);
        }
    }

    fn on_frame(&mut self, ctx: &egui::Context, cx: &mut Cx<'_>) {
        if !self.open {
            return;
        }
        // A tab saved under a new name, or a window switched to.
        if cx.document_path() != self.for_path.as_deref() {
            self.refresh(cx);
        }
        let mut open = true;
        let mut close = false;
        let mut refresh = false;
        let mut copy = None;
        egui::Window::new("File properties")
            .id(egui::Id::unique(WINDOW_ID))
            .collapsible(false)
            .resizable(true)
            .default_width(460.0)
            .open(&mut open)
            .show(ctx, |ui| {
                match &self.shown {
                    Shown::NoFile => {
                        ui.label("This tab has no file yet. Save it to see its properties.");
                    }
                    Shown::Failed { path, error } => {
                        ui.add(egui::Label::new(path.display().to_string()).selectable(true));
                        ui.colored_label(
                            ui.visuals().error_fg_color,
                            format!("Could not read the file: {error}"),
                        );
                    }
                    Shown::Read(info) => show_info(ui, info),
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(self.for_path.is_some(), egui::Button::new("Copy path"))
                        .clicked()
                    {
                        copy = self.for_path.as_ref().map(|p| p.display().to_string());
                    }
                    if ui.button("Refresh").clicked() {
                        refresh = true;
                    }
                    if ui.add(theme::primary_button(ui, "Close")).clicked() {
                        close = true;
                    }
                });
            });
        if let Some(text) = copy {
            ctx.copy_text(text);
            cx.actions.info("Copied the file's path.");
        }
        if refresh {
            self.refresh(cx);
        }
        if close || !open {
            self.open = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use desk_shell::{Actions, DocumentView};
    use std::path::Path;

    /// A tab that is nothing but a path.
    struct FileTab(Option<PathBuf>);

    impl DocumentView for FileTab {
        fn title(&self) -> String {
            "tab".into()
        }
        fn path(&self) -> Option<&Path> {
            self.0.as_deref()
        }
        fn show(&mut self, _ui: &mut egui::Ui, _take_focus: bool, _actions: &mut Actions) {}
        fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
            self
        }
    }

    fn tab(path: Option<&Path>) -> Box<dyn DocumentView> {
        Box::new(FileTab(path.map(Path::to_path_buf)))
    }

    #[test]
    fn showing_reads_the_active_tabs_file_and_follows_tab_changes() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        std::fs::write(&a, "aa").unwrap();
        std::fs::write(&b, "bbbb").unwrap();
        let mut plugin = FileInfoPlugin::new();
        let mut actions = Actions::default();

        let mut first = tab(Some(&a));
        plugin.run_command(SHOW, &mut Cx::new(&mut actions, Some(&mut first)));
        assert!(plugin.is_open());
        assert_eq!(plugin.shown().unwrap().size, 2);

        let mut second = tab(Some(&b));
        plugin.on_event(
            Event::ActiveDocumentChanged,
            &mut Cx::new(&mut actions, Some(&mut second)),
        );
        assert_eq!(plugin.shown().unwrap().path, b);
        assert_eq!(plugin.shown().unwrap().size, 4);

        let mut untitled = tab(None);
        plugin.on_event(
            Event::ActiveDocumentChanged,
            &mut Cx::new(&mut actions, Some(&mut untitled)),
        );
        assert!(
            plugin.shown().is_none(),
            "a tab with no file shows no facts"
        );
    }

    #[test]
    fn it_is_greyed_out_for_a_tab_without_a_file() {
        let plugin = FileInfoPlugin::new();
        let mut actions = Actions::default();
        let mut untitled = tab(None);
        assert!(!plugin.can_run(SHOW, &mut Cx::new(&mut actions, Some(&mut untitled))));
        assert!(!plugin.can_run(SHOW, &mut Cx::new(&mut actions, None)));
    }

    #[test]
    fn a_closed_window_does_not_reread_on_tab_changes() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        std::fs::write(&a, "aa").unwrap();
        let mut plugin = FileInfoPlugin::new();
        let mut actions = Actions::default();
        let mut first = tab(Some(&a));
        plugin.on_event(
            Event::ActiveDocumentChanged,
            &mut Cx::new(&mut actions, Some(&mut first)),
        );
        assert!(plugin.shown().is_none());
    }
}
