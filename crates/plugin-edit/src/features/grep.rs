//! Find in files: search every file of a folder, in a side panel.
//!
//! The folder is the workspace's by default; "Find in folder…" on the
//! workspace tree starts from the folder clicked. Options: match case, whole
//! words, regular expression; the folder alone or its subfolders (to a
//! depth); files to include (`*.rs; .md; txt`) and files and folders to
//! leave out (`.git; target`); hidden files; a size limit; a limit on
//! results. The search runs in the background and can be stopped; results
//! show as they come, grouped by file.
//!
//! A click on a result opens the file in the preview tab with the match
//! selected; a double click keeps the tab. F4 and Shift+F4 step through the
//! results. The results can be copied, or opened as a text tab.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use desk_shell::{Action, CommandSpec, Cx, Plugin, PluginInfo, Shortcut};
use desk_ui::{icons, theme};
use edicore_text::{ByteOffset, LogicalLine, LogicalPos};
use egui::{Key, Modifiers};
use serde_json::json;

use super::find::{FindOptions, build_pattern};
use super::grep_search::{self, Counts, FileHits, GrepMessage, GrepQuery};
use crate::document::TextDocument;
use crate::shared::Shared;

const ID: &str = "grep";
/// Queries and include filters remembered.
const HISTORY: usize = 20;
/// A file asked to open is given this long to load before the match to
/// select in it is forgotten.
const OPEN_WAIT: Duration = Duration::from_secs(20);
/// Choices for "Files to include".
const PRESETS: [(&str, &str); 6] = [
    ("All files", ""),
    ("Text", "txt; md; log; csv; json; xml; yaml; yml; ini; toml"),
    (
        "Source code",
        "rs; c; h; cpp; hpp; cs; java; kt; go; py; rb; js; ts; tsx; jsx; php; swift",
    ),
    ("Web", "html; htm; css; scss; js; ts; vue; svelte"),
    ("Scripts", "sh; bat; cmd; ps1; py"),
    ("Config", "json; yaml; yml; toml; ini; conf; cfg; xml; env"),
];
const DEFAULT_EXCLUDE: &str = ".git; target; node_modules";

/// The search under way.
struct Running {
    rx: Receiver<GrepMessage>,
    cancel: Arc<AtomicBool>,
    started: Instant,
    /// The folder being read, last heard.
    at: PathBuf,
}

/// How the last search ended.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Finished {
    truncated: bool,
    cancelled: bool,
    took: Duration,
}

/// One file of the results.
struct FileResult {
    hits: FileHits,
    collapsed: bool,
}

/// A match to select once its file is in front.
struct Pending {
    path: PathBuf,
    line: u32,
    bytes: std::ops::Range<usize>,
    asked: Instant,
}

/// A line of the results list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListRow {
    File(usize),
    Line(usize, usize),
}

#[expect(clippy::struct_excessive_bools, reason = "legacy")]
pub struct GrepPlugin {
    shared: Shared,
    query: String,
    options: FindOptions,
    folder: String,
    subfolders: bool,
    /// Levels below the folder, 0 for all.
    depth: u32,
    include: String,
    exclude: String,
    skip_hidden: bool,
    max_file_mb: u32,
    max_lines: u32,
    history: Vec<String>,
    include_history: Vec<String>,
    focus_query: bool,
    running: Option<Running>,
    results: Vec<FileResult>,
    counts: Counts,
    finished: Option<Finished>,
    error: Option<String>,
    /// What was searched for, for the text of the results.
    searched: Option<(String, PathBuf)>,
    /// The result stepped to last, by F4 or a click.
    current: Option<(usize, usize)>,
    scroll_to_current: bool,
    pending: Option<Pending>,
}

impl GrepPlugin {
    pub fn new(shared: Shared) -> Self {
        Self {
            shared,
            query: String::new(),
            options: FindOptions::default(),
            folder: String::new(),
            subfolders: true,
            depth: 0,
            include: String::new(),
            exclude: DEFAULT_EXCLUDE.to_string(),
            skip_hidden: true,
            max_file_mb: 20,
            max_lines: 10_000,
            history: Vec::new(),
            include_history: Vec::new(),
            focus_query: false,
            running: None,
            results: Vec::new(),
            counts: Counts::default(),
            finished: None,
            error: None,
            searched: None,
            current: None,
            scroll_to_current: false,
            pending: None,
        }
    }

    fn workspace_root(&self) -> Option<PathBuf> {
        self.shared.borrow().workspace_root.clone()
    }

    /// The query the panel holds, ready to run.
    fn build_query(&self) -> Result<GrepQuery, String> {
        if self.query.is_empty() {
            return Err("Type what to find.".to_string());
        }
        let root = PathBuf::from(self.folder.trim());
        if self.folder.trim().is_empty() {
            return Err("Choose a folder to search.".to_string());
        }
        if !root.is_dir() {
            return Err(format!("“{}” is not a folder.", root.display()));
        }
        let pattern = build_pattern(&self.query, self.options)
            .map_err(|e| format!("The regular expression has an error: {e}"))?;
        Ok(GrepQuery {
            pattern,
            literal: !self.options.regex,
            root,
            subfolders: self.subfolders,
            max_depth: (self.depth > 0).then_some(self.depth as usize),
            include: grep_search::parse_include(&self.include),
            exclude: grep_search::parse_exclude(&self.exclude),
            skip_hidden: self.skip_hidden,
            max_file_bytes: u64::from(self.max_file_mb.max(1)) * 1024 * 1024,
            max_lines: self.max_lines.max(1) as usize,
        })
    }

    /// Start searching with what the panel holds.
    pub fn start(&mut self) {
        self.stop();
        let query = match self.build_query() {
            Ok(q) => q,
            Err(e) => {
                self.error = Some(e);
                return;
            }
        };
        remember(&mut self.history, &self.query);
        if !self.include.trim().is_empty() {
            remember(&mut self.include_history, self.include.trim());
        }
        self.error = None;
        self.results.clear();
        self.counts = Counts::default();
        self.finished = None;
        self.current = None;
        self.searched = Some((self.query.clone(), query.root.clone()));
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let at = query.root.clone();
        std::thread::spawn(move || grep_search::run(&query, &flag, &tx));
        self.running = Some(Running {
            rx,
            cancel,
            started: Instant::now(),
            at,
        });
    }

    /// Stop the search under way, keeping what it found.
    pub fn stop(&mut self) {
        if let Some(running) = &self.running {
            running.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Take in what the search sent since the last frame.
    pub fn poll(&mut self) {
        let Some(running) = &mut self.running else {
            return;
        };
        let mut done = None;
        while let Ok(message) = running.rx.try_recv() {
            match message {
                GrepMessage::Found(hits) => {
                    self.results.push(FileResult {
                        hits,
                        collapsed: false,
                    });
                }
                GrepMessage::Progress(counts, at) => {
                    self.counts = counts;
                    running.at = at;
                }
                GrepMessage::Done {
                    counts,
                    truncated,
                    cancelled,
                } => {
                    self.counts = counts;
                    done = Some(Finished {
                        truncated,
                        cancelled,
                        took: running.started.elapsed(),
                    });
                }
            }
        }
        if let Some(finished) = done {
            self.finished = Some(finished);
            self.running = None;
        }
    }

    /// Every result line, in order.
    fn all_lines(&self) -> Vec<(usize, usize)> {
        self.results
            .iter()
            .enumerate()
            .flat_map(|(f, r)| (0..r.hits.lines.len()).map(move |l| (f, l)))
            .collect()
    }

    /// Step to the next or previous result and open it.
    fn step(&mut self, backward: bool, cx: &mut Cx<'_>) {
        let all = self.all_lines();
        if all.is_empty() {
            cx.actions.info("No results to step through");
            return;
        }
        let at = self.current.and_then(|c| all.iter().position(|&x| x == c));
        let next = match (at, backward) {
            (None, false) => 0,
            (None, true) => all.len() - 1,
            (Some(i), false) => (i + 1) % all.len(),
            (Some(i), true) => (i + all.len() - 1) % all.len(),
        };
        let (f, l) = all[next];
        self.results[f].collapsed = false;
        self.scroll_to_current = true;
        self.open_result(f, l, false, cx);
    }

    /// Open the file of a result with its match selected: in the preview
    /// tab, or in a tab of its own when `keep`.
    fn open_result(&mut self, file: usize, line: usize, keep: bool, cx: &mut Cx<'_>) {
        let Some(result) = self.results.get(file) else {
            return;
        };
        let Some(hit) = result.hits.lines.get(line) else {
            return;
        };
        let path = result.hits.path.clone();
        self.current = Some((file, line));
        self.pending = Some(Pending {
            path: path.clone(),
            line: hit.line,
            bytes: hit.ranges.first().cloned().unwrap_or(0..0),
            asked: Instant::now(),
        });
        if keep {
            cx.actions.push(Action::OpenPath(path));
            cx.actions.push(Action::FocusDocument);
        } else {
            cx.actions.push(Action::OpenPathPreview(path));
        }
    }

    /// Select the match asked for, once its file is the tab in front.
    fn select_pending(&mut self, cx: &mut Cx<'_>) {
        let Some(pending) = &self.pending else {
            return;
        };
        if pending.asked.elapsed() > OPEN_WAIT {
            self.pending = None;
            return;
        }
        if cx.document_path() != Some(pending.path.as_path()) {
            return;
        }
        let Some(pending) = self.pending.take() else {
            return;
        };
        // Another kind of tab (a log, say) opens without a selection.
        if let Some(doc) = cx.document::<TextDocument>() {
            let pos = |byte: usize| LogicalPos {
                line: LogicalLine(pending.line),
                byte: ByteOffset(byte as u32),
            };
            doc.select(pos(pending.bytes.start), pos(pending.bytes.end));
        }
    }

    /// The results as text: a heading, then `path(line,column): text`.
    pub fn results_text(&self) -> String {
        let mut out = String::new();
        if let Some((query, root)) = &self.searched {
            out.push_str(&format!("Find in files: {query}\n"));
            out.push_str(&format!("Folder: {}\n", root.display()));
            if !self.include.trim().is_empty() {
                out.push_str(&format!("Files to include: {}\n", self.include.trim()));
            }
            if !self.exclude.trim().is_empty() {
                out.push_str(&format!("Excluded: {}\n", self.exclude.trim()));
            }
            out.push_str(&format!("{}\n\n", self.summary()));
        }
        for result in &self.results {
            for hit in &result.hits.lines {
                out.push_str(&format!(
                    "{}({},{}): {}\n",
                    result.hits.path.display(),
                    hit.line + 1,
                    hit.column,
                    hit.text
                ));
            }
        }
        out
    }

    /// "12 matches in 3 files" and what was passed over.
    fn summary(&self) -> String {
        let c = &self.counts;
        let n = |v: usize| theme::format_count(v as u64);
        let mut text = format!(
            "{} {} in {} {} ({} searched",
            n(c.matches),
            plural(c.matches, "match", "matches"),
            n(c.matched_files),
            plural(c.matched_files, "file", "files"),
            n(c.searched),
        );
        if c.skipped_binary > 0 {
            text.push_str(&format!(", {} binary skipped", n(c.skipped_binary)));
        }
        if c.skipped_large > 0 {
            text.push_str(&format!(", {} too large", n(c.skipped_large)));
        }
        if c.unreadable > 0 {
            text.push_str(&format!(", {} unreadable", n(c.unreadable)));
        }
        text.push(')');
        if let Some(f) = &self.finished {
            if f.truncated {
                text.push_str(&format!(
                    " — stopped at {} lines",
                    n(self.max_lines as usize)
                ));
            }
            if f.cancelled {
                text.push_str(" — stopped");
            }
        }
        text
    }

    /// The folder the panel starts in: the one asked for, else the one it
    /// had, else the workspace's, else the folder of the file in front.
    fn choose_folder(&mut self, asked: Option<PathBuf>, cx: &mut Cx<'_>) {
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
    fn show_form(&mut self, ui: &mut egui::Ui, cx: &mut Cx<'_>) {
        let p = desk_ui::Palette::for_ui(ui);
        let mut search = false;
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let history = !self.history.is_empty();
            let width = ui.available_width() - if history { 28.0 } else { 0.0 };
            let query = ui.add(
                egui::TextEdit::singleline(&mut self.query)
                    .hint_text("Find in files")
                    .desired_width(width),
            );
            if std::mem::take(&mut self.focus_query) {
                query.request_focus();
            }
            if query.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                search = true;
            }
            if history {
                ui.menu_button(icons::CLOCK_COUNTER_CLOCKWISE, |ui| {
                    for past in self.history.clone() {
                        if ui.button(&past).clicked() {
                            self.query = past;
                            search = true;
                            ui.close_menu();
                        }
                    }
                    ui.separator();
                    if ui.button("Clear history").clicked() {
                        self.history.clear();
                        ui.close_menu();
                    }
                })
                .response
                .on_hover_text("Recent searches");
            }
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
                            ui.close_menu();
                        }
                    }
                    if !self.include_history.is_empty() {
                        ui.separator();
                        for past in self.include_history.clone() {
                            if ui.button(&past).clicked() {
                                self.include = past;
                                ui.close_menu();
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
    fn show_results(&mut self, ui: &mut egui::Ui, cx: &mut Cx<'_>) {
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
            let response = ui.interact(rect, ui.id().with(("grep_row", i)), egui::Sense::click());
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
                                ui.close_menu();
                            }
                            if ui.button("Open in new window").clicked() {
                                cx.actions.push(Action::OpenPathInNewWindow(path.clone()));
                                ui.close_menu();
                            }
                            if ui.button("Copy path").clicked() {
                                ui.ctx().copy_text(path.to_string_lossy().to_string());
                                ui.close_menu();
                            }
                            if ui.button("Remove from results").clicked() {
                                toggle = None;
                                self.results[f].hits.lines.clear();
                                ui.close_menu();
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
                            ui.close_menu();
                        }
                        if ui.button("Copy line").clicked() {
                            ui.ctx().copy_text(text.clone());
                            ui.close_menu();
                        }
                        if ui.button("Copy path and line").clicked() {
                            ui.ctx()
                                .copy_text(format!("{}:{line_no}", path.to_string_lossy()));
                            ui.close_menu();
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

    fn list_rows(&self) -> Vec<ListRow> {
        let mut rows = Vec::new();
        for (f, result) in self.results.iter().enumerate() {
            rows.push(ListRow::File(f));
            if !result.collapsed {
                rows.extend((0..result.hits.lines.len()).map(|l| ListRow::Line(f, l)));
            }
        }
        rows
    }

    fn paint_file_row(&self, ui: &egui::Ui, rect: egui::Rect, response: &egui::Response, f: usize) {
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
        let galley = ui.fonts(|fonts| fonts.layout_job(job));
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
    fn paint_line_row(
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
        let galley = ui.fonts(|fonts| fonts.layout_job(job));
        ui.painter().galley(
            egui::pos2(number_right + 8.0, mid - galley.size().y / 2.0),
            galley,
            p.ink,
        );
    }
}

/// Put `value` first in `list`, once, keeping at most [`HISTORY`].
fn remember(list: &mut Vec<String>, value: &str) {
    list.retain(|v| v != value);
    list.insert(0, value.to_string());
    list.truncate(HISTORY);
}

fn plural<'a>(n: usize, one: &'a str, many: &'a str) -> &'a str {
    if n == 1 { one } else { many }
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::EditShared;

    fn plugin_on(root: &Path) -> GrepPlugin {
        let mut plugin = GrepPlugin::new(EditShared::new());
        plugin.folder = root.to_string_lossy().to_string();
        plugin
    }

    /// Run the search the panel holds to the end.
    fn finish(plugin: &mut GrepPlugin) {
        plugin.start();
        let deadline = Instant::now() + Duration::from_secs(10);
        while plugin.is_running() {
            assert!(Instant::now() < deadline, "the search did not finish");
            plugin.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_search_from_the_panel_finds_lines_and_writes_them_as_text() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("a.txt"), "one\n  two needle\n").unwrap();
        std::fs::write(root.join("sub/b.md"), "needle\n").unwrap();
        std::fs::write(root.join("c.rs"), "needle\n").unwrap();
        let mut plugin = plugin_on(root);
        plugin.query = "needle".to_string();
        plugin.include = "txt md".to_string();
        finish(&mut plugin);
        assert_eq!(plugin.error, None);
        assert_eq!(plugin.results.len(), 2);
        assert_eq!(plugin.counts.matches, 2);
        let text = plugin.results_text();
        assert!(text.starts_with("Find in files: needle\n"), "{text}");
        assert!(text.contains("2 matches in 2 files"), "{text}");
        let a = format!("{}(2,7):   two needle\n", root.join("a.txt").display());
        assert!(text.contains(&a), "{text}");
        assert!(!text.contains("c.rs"), "{text}");
        // Remembered, for the history menu.
        assert_eq!(plugin.history, ["needle"]);
        assert_eq!(plugin.include_history, ["txt md"]);
    }

    #[test]
    fn the_panel_says_what_is_wrong_before_searching() {
        let dir = tempfile::tempdir().unwrap();
        let mut plugin = plugin_on(dir.path());
        plugin.start();
        assert_eq!(plugin.error.as_deref(), Some("Type what to find."));
        plugin.query = "(".to_string();
        plugin.options.regex = true;
        plugin.start();
        assert!(
            plugin
                .error
                .as_deref()
                .unwrap()
                .contains("regular expression")
        );
        plugin.folder = dir.path().join("missing").to_string_lossy().to_string();
        plugin.start();
        assert!(plugin.error.as_deref().unwrap().contains("is not a folder"));
        assert!(!plugin.is_running());
    }

    #[test]
    fn settings_and_history_come_back_after_a_restart() {
        let mut plugin = GrepPlugin::new(EditShared::new());
        plugin.query = "x".to_string();
        plugin.options.regex = true;
        plugin.include = "*.rs".to_string();
        plugin.subfolders = false;
        plugin.depth = 3;
        plugin.history = vec!["x".to_string(), "y".to_string()];
        let state = plugin.save_state().unwrap();
        let mut again = GrepPlugin::new(EditShared::new());
        again.load_state(&state);
        assert_eq!(again.query, "x");
        assert!(again.options.regex);
        assert_eq!(again.include, "*.rs");
        assert!(!again.subfolders);
        assert_eq!(again.depth, 3);
        assert_eq!(again.history, ["x", "y"]);
        assert_eq!(again.exclude, DEFAULT_EXCLUDE);
    }

    #[test]
    fn history_keeps_the_latest_first_without_repeats() {
        let mut list = Vec::new();
        for v in ["a", "b", "a"] {
            remember(&mut list, v);
        }
        assert_eq!(list, ["a", "b"]);
        for i in 0..30 {
            remember(&mut list, &i.to_string());
        }
        assert_eq!(list.len(), HISTORY);
        assert_eq!(list[0], "29");
    }
}
