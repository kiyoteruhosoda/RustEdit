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

mod plugin;

mod panel;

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

#[cfg(test)]
mod tests;
