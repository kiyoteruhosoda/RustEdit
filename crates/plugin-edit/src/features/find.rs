//! Find and replace, in a side panel.

use std::sync::Arc;
use std::time::{Duration, Instant};

use desk_shell::{Action, CommandSpec, Cx, Event, Plugin, PluginInfo, Shortcut};
use desk_ui::theme;
use edicore_render::sources::{SearchHit, SearchHitSource};
use edicore_text::{ByteOffset, Document, LogicalLine, LogicalPos};
use egui::{Key, Modifiers};
use regex::{NoExpand, Regex, RegexBuilder};

use crate::document::TextDocument;
use crate::shared::Shared;
use crate::target::rgba;

const ID: &str = "find";
/// Beyond this the list stops growing; the panel says so.
const MAX_HITS: usize = 200_000;
/// Wait for a pause in typing before walking the whole document again.
const DEBOUNCE: Duration = Duration::from_millis(120);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FindOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

/// The one pattern everything goes through: plain text is an escaped regex.
pub fn build_pattern(query: &str, options: FindOptions) -> Result<Regex, regex::Error> {
    let core = if options.regex {
        query.to_string()
    } else {
        regex::escape(query)
    };
    let pattern = if options.whole_word {
        format!(r"\b(?:{core})\b")
    } else {
        core
    };
    RegexBuilder::new(&pattern)
        .case_insensitive(!options.case_sensitive)
        .build()
}

/// A line's text, without its line break if it comes with one.
fn line_body(line: &str) -> &str {
    line.trim_end_matches(['\r', '\n'])
}

/// Every non-empty match, and whether the list was cut short.
pub fn find_hits(doc: &Document, pattern: &Regex) -> (Vec<SearchHit>, bool) {
    let mut hits = Vec::new();
    for index in 0..doc.line_count() {
        let line: String = doc.line(LogicalLine(index)).into();
        let body = line_body(&line);
        for m in pattern.find_iter(body) {
            if m.is_empty() {
                continue;
            }
            if hits.len() == MAX_HITS {
                return (hits, true);
            }
            hits.push(SearchHit {
                line: LogicalLine(index),
                bytes: ByteOffset(m.start() as u32)..ByteOffset(m.end() as u32),
            });
        }
    }
    (hits, false)
}

/// The document's text with every match replaced, and how many there were.
/// Line by line, the same as searching, so what was highlighted is what goes.
pub fn replace_all(
    doc: &Document,
    pattern: &Regex,
    replacement: &str,
    options: FindOptions,
) -> (String, usize) {
    let mut out = String::with_capacity(doc.len_bytes());
    let mut count = 0;
    for index in 0..doc.line_count() {
        let line: String = doc.line(LogicalLine(index)).into();
        let body = line_body(&line);
        count += pattern.find_iter(body).filter(|m| !m.is_empty()).count();
        if options.regex {
            out.push_str(&pattern.replace_all(body, replacement));
        } else {
            out.push_str(&pattern.replace_all(body, NoExpand(replacement)));
        }
        // `Document::line` hands back the text alone. Dropping the break here
        // would squash the whole document onto one line.
        if let Some(line_break) = doc.line_break(LogicalLine(index)) {
            out.push_str(line_break.as_str());
        }
    }
    (out, count)
}

/// Index of the first hit at or after `pos`, wrapping to the start.
pub fn next_hit(hits: &[SearchHit], pos: LogicalPos) -> Option<usize> {
    if hits.is_empty() {
        return None;
    }
    let after = hits.partition_point(|h| (h.line, h.bytes.start) < (pos.line, pos.byte));
    Some(if after == hits.len() { 0 } else { after })
}

/// Index of the last hit that ends at or before `pos`, wrapping to the end.
pub fn prev_hit(hits: &[SearchHit], pos: LogicalPos) -> Option<usize> {
    if hits.is_empty() {
        return None;
    }
    let before = hits.partition_point(|h| (h.line, h.bytes.end) <= (pos.line, pos.byte));
    Some(if before == 0 {
        hits.len() - 1
    } else {
        before - 1
    })
}

pub struct FindPlugin {
    shared: Shared,
    source: Option<Arc<SearchHitSource>>,
    query: String,
    replacement: String,
    options: FindOptions,
    hits: Vec<SearchHit>,
    truncated: bool,
    error: Option<String>,
    current: Option<usize>,
    /// Hits no longer match the document or the query.
    dirty_since: Option<Instant>,
    focus_query: bool,
}

impl FindPlugin {
    pub fn new(shared: Shared) -> Self {
        Self {
            shared,
            source: None,
            query: String::new(),
            replacement: String::new(),
            options: FindOptions::default(),
            hits: Vec::new(),
            truncated: false,
            error: None,
            current: None,
            dirty_since: None,
            focus_query: false,
        }
    }

    fn pattern(&mut self) -> Option<Regex> {
        if self.query.is_empty() {
            self.error = None;
            return None;
        }
        match build_pattern(&self.query, self.options) {
            Ok(pattern) => {
                self.error = None;
                Some(pattern)
            }
            Err(e) => {
                self.error = Some(first_line(&e.to_string()));
                None
            }
        }
    }

    fn refresh(&mut self, cx: &mut Cx<'_>) {
        self.dirty_since = None;
        let pattern = self.pattern();
        let Some(doc) = cx.document::<TextDocument>() else {
            self.publish(Vec::new(), false, None);
            return;
        };
        let (hits, truncated) = match pattern {
            Some(pattern) => find_hits(doc.view().document(), &pattern),
            None => (Vec::new(), false),
        };
        // Overview marks are per display row, which is the view's to answer.
        let view = doc.view();
        let rows: Vec<u32> = hits
            .iter()
            .map(|h| {
                crate::document::row_of(
                    view,
                    LogicalPos {
                        line: h.line,
                        byte: h.bytes.start,
                    },
                )
                .0
            })
            .collect();
        self.publish(hits, truncated, Some(rows));
    }

    fn publish(&mut self, hits: Vec<SearchHit>, truncated: bool, marks: Option<Vec<u32>>) {
        if let Some(source) = &self.source {
            source.set_hits(hits.clone());
        }
        self.hits = hits;
        self.truncated = truncated;
        if self.current.is_some_and(|c| c >= self.hits.len()) {
            self.current = None;
        }
        self.shared
            .borrow_mut()
            .set_marks(ID, marks.unwrap_or_default());
    }

    fn go(&mut self, cx: &mut Cx<'_>, backward: bool) {
        self.refresh(cx);
        let hits = &self.hits;
        let Some(doc) = cx.document::<TextDocument>() else {
            return;
        };
        let caret = doc.view().caret();
        let (from_start, from_end) = caret.selection().unwrap_or((caret.pos, caret.pos));
        let index = if backward {
            prev_hit(hits, from_start)
        } else {
            next_hit(hits, from_end)
        };
        if let Some(index) = index {
            let hit = &hits[index];
            doc.select(
                LogicalPos {
                    line: hit.line,
                    byte: hit.bytes.start,
                },
                LogicalPos {
                    line: hit.line,
                    byte: hit.bytes.end,
                },
            );
            self.current = Some(index);
        }
    }

    fn replace_current(&mut self, cx: &mut Cx<'_>) {
        let Some(pattern) = self.pattern() else {
            return;
        };
        let regex_mode = self.options.regex;
        let replacement = self.replacement.clone();
        if let Some(doc) = cx.document::<TextDocument>() {
            // Only what is selected and really is a match gets replaced; the
            // first press on an unselected caret just finds the next one.
            let selected = doc.view().selected_text().unwrap_or_default();
            let whole = pattern.find(&selected).is_some_and(|m| {
                m.start() == 0 && m.end() == selected.len() && !selected.is_empty()
            });
            if whole {
                let text = if regex_mode {
                    pattern
                        .replace(&selected, replacement.as_str())
                        .into_owned()
                } else {
                    replacement
                };
                doc.replace_selection(&text);
            }
        }
        self.go(cx, false);
    }

    fn replace_everything(&mut self, cx: &mut Cx<'_>) {
        let Some(pattern) = self.pattern() else {
            return;
        };
        let options = self.options;
        let replacement = self.replacement.clone();
        let Some(doc) = cx.document::<TextDocument>() else {
            return;
        };
        let (text, count) = replace_all(doc.view().document(), &pattern, &replacement, options);
        if count > 0 {
            doc.replace_all_text(&text);
        }
        cx.actions.info(match count {
            0 => "Nothing to replace".to_string(),
            1 => "Replaced 1 match".to_string(),
            n => format!("Replaced {} matches", theme::format_count(n as u64)),
        });
        self.refresh(cx);
    }
}

fn first_line(text: &str) -> String {
    text.lines().last().unwrap_or(text).trim().to_string()
}

impl Plugin for FindPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: ID,
            name: "Find and replace",
            description: "Ctrl+F opens a panel to search with text or a regular expression.",
            default_enabled: true,
            required: false,
        }
    }

    fn commands(&self) -> Vec<CommandSpec> {
        vec![
            CommandSpec::new("find.open", "Find")
                .icon(desk_ui::icons::MAGNIFYING_GLASS)
                .menu("Edit")
                .shortcut(Shortcut::ctrl(Key::F)),
            CommandSpec::new("find.replace", "Replace")
                .icon(desk_ui::icons::SWAP)
                .menu("Edit")
                .shortcut(Shortcut::ctrl(Key::H)),
            CommandSpec::new("find.next", "Find next")
                .icon(desk_ui::icons::CARET_DOWN)
                .menu("Edit")
                .shortcut(Shortcut::plain(Key::F3)),
            CommandSpec::new("find.prev", "Find previous")
                .icon(desk_ui::icons::CARET_UP)
                .menu("Edit")
                .shortcut(Shortcut::new(Modifiers::SHIFT, Key::F3)),
        ]
    }

    fn applies(&self, _id: &str, cx: &mut Cx<'_>) -> bool {
        cx.document::<TextDocument>().is_some()
    }

    fn run_command(&mut self, id: &str, cx: &mut Cx<'_>) {
        match id {
            "find.open" | "find.replace" => {
                // A word selected in the text is what people want to find.
                if let Some(doc) = cx.document::<TextDocument>()
                    && let Some(selected) = doc.view().selected_text()
                    && !selected.contains(['\n', '\r'])
                {
                    self.query = selected;
                }
                self.focus_query = true;
                cx.actions.push(Action::ShowPanel(ID));
                self.refresh(cx);
            }
            "find.next" => self.go(cx, false),
            "find.prev" => self.go(cx, true),
            _ => {}
        }
    }

    fn on_disable(&mut self, _cx: &mut Cx<'_>) {
        self.source = None;
        self.hits.clear();
        let mut shared = self.shared.borrow_mut();
        shared.set_sources(ID, Vec::new());
        shared.set_marks(ID, Vec::new());
    }

    fn on_event(&mut self, event: Event, cx: &mut Cx<'_>) {
        match event {
            Event::ThemeChanged { dark } => {
                let palette = desk_ui::Palette::of(dark);
                let ground = palette.ground.lerp_to_gamma(palette.hit, 0.45);
                let source = Arc::new(SearchHitSource::new(rgba(ground)));
                source.set_hits(self.hits.clone());
                self.source = Some(source.clone());
                self.shared.borrow_mut().set_sources(ID, vec![source]);
            }
            Event::Edited => self.dirty_since = Some(Instant::now()),
            Event::ActiveDocumentChanged => self.refresh(cx),
            _ => {}
        }
    }

    fn on_frame(&mut self, ctx: &egui::Context, cx: &mut Cx<'_>) {
        if let Some(since) = self.dirty_since {
            if since.elapsed() >= DEBOUNCE {
                self.refresh(cx);
            } else {
                ctx.request_repaint_after(DEBOUNCE);
            }
        }
    }

    fn panel_title(&self) -> Option<&str> {
        Some("Find")
    }

    fn panel_applies(&self, cx: &mut Cx<'_>) -> bool {
        cx.document::<TextDocument>().is_some()
    }

    fn show_panel(&mut self, ui: &mut egui::Ui, cx: &mut Cx<'_>) {
        let p = desk_ui::Palette::for_ui(ui);
        ui.add_space(4.0);
        let query = ui.add(
            egui::TextEdit::singleline(&mut self.query)
                .hint_text("Find")
                .desired_width(f32::INFINITY),
        );
        if std::mem::take(&mut self.focus_query) {
            query.request_focus();
        }
        if query.changed() {
            self.dirty_since = Some(Instant::now());
        }
        let submitted = query.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        if submitted {
            let backward = ui.input(|i| i.modifiers.shift);
            self.go(cx, backward);
            query.request_focus();
        }

        ui.horizontal(|ui| {
            let mut changed = false;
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
                    changed = true;
                }
            }
            if changed {
                self.dirty_since = Some(Instant::now());
            }
        });

        if let Some(error) = &self.error {
            ui.colored_label(p.error, error);
        } else if !self.query.is_empty() {
            let total = theme::format_count(self.hits.len() as u64);
            let text = match (self.current, self.truncated) {
                (_, true) => format!("First {total} matches"),
                (Some(c), false) => format!("{} of {total}", theme::format_count(c as u64 + 1)),
                (None, false) if self.hits.is_empty() => "No matches".to_string(),
                (None, false) => format!("{total} matches"),
            };
            ui.colored_label(p.ink_dim, text);
        }

        ui.horizontal(|ui| {
            if ui.button("‹ Previous").on_hover_text("Shift+F3").clicked() {
                self.go(cx, true);
            }
            if ui.button("Next ›").on_hover_text("F3").clicked() {
                self.go(cx, false);
            }
        });

        ui.add_space(8.0);
        ui.add(
            egui::TextEdit::singleline(&mut self.replacement)
                .hint_text("Replace with")
                .desired_width(f32::INFINITY),
        );
        ui.horizontal(|ui| {
            if ui.button("Replace").clicked() {
                self.replace_current(cx);
            }
            if ui.button("Replace all").clicked() {
                self.replace_everything(cx);
            }
        });

        if ui.input(|i| i.key_pressed(Key::Escape)) {
            cx.actions.push(Action::HidePanel);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(line: u32, byte: u32) -> LogicalPos {
        LogicalPos {
            line: LogicalLine(line),
            byte: ByteOffset(byte),
        }
    }

    fn pattern(query: &str, options: FindOptions) -> Regex {
        build_pattern(query, options).unwrap()
    }

    #[test]
    fn plain_text_is_not_treated_as_a_pattern() {
        let doc = Document::from_text("a.b axb\n");
        let (hits, _) = find_hits(&doc, &pattern("a.b", FindOptions::default()));
        assert_eq!(hits.len(), 1);
    }

    #[test]
    fn options_change_what_matches() {
        let doc = Document::from_text("Error error terror\n");
        let count = |o| find_hits(&doc, &pattern("error", o)).0.len();
        assert_eq!(count(FindOptions::default()), 3);
        assert_eq!(
            count(FindOptions {
                case_sensitive: true,
                ..FindOptions::default()
            }),
            2
        );
        assert_eq!(
            count(FindOptions {
                whole_word: true,
                ..FindOptions::default()
            }),
            2
        );
    }

    #[test]
    fn a_broken_regex_is_an_error_not_a_panic() {
        assert!(
            build_pattern(
                "(",
                FindOptions {
                    regex: true,
                    ..FindOptions::default()
                }
            )
            .is_err()
        );
    }

    #[test]
    fn stepping_wraps_at_both_ends() {
        let doc = Document::from_text("x\nx\nx\n");
        let (hits, _) = find_hits(&doc, &pattern("x", FindOptions::default()));
        assert_eq!(next_hit(&hits, pos(0, 0)), Some(0));
        assert_eq!(next_hit(&hits, pos(0, 1)), Some(1));
        assert_eq!(next_hit(&hits, pos(2, 1)), Some(0));
        assert_eq!(prev_hit(&hits, pos(2, 0)), Some(1));
        assert_eq!(prev_hit(&hits, pos(0, 0)), Some(2));
        assert_eq!(next_hit(&[], pos(0, 0)), None);
    }

    #[test]
    fn replace_all_keeps_line_endings_and_counts() {
        let doc = Document::from_text("cat cat\r\ndog\ncat");
        let (text, count) = replace_all(
            &doc,
            &pattern("cat", FindOptions::default()),
            "$1 dog",
            FindOptions::default(),
        );
        assert_eq!(count, 3);
        // `$1` is literal outside regex mode.
        assert_eq!(text, "$1 dog $1 dog\r\ndog\n$1 dog");
    }

    #[test]
    fn regex_replacements_can_use_groups() {
        let options = FindOptions {
            regex: true,
            ..FindOptions::default()
        };
        let doc = Document::from_text("key=value\n");
        let (text, _) = replace_all(&doc, &pattern(r"(\w+)=(\w+)", options), "$2=$1", options);
        assert_eq!(text, "value=key\n");
    }

    #[test]
    fn matches_do_not_reach_into_the_line_break() {
        let doc = Document::from_text("end\r\n");
        let regex = FindOptions {
            regex: true,
            ..FindOptions::default()
        };
        let (hits, _) = find_hits(&doc, &pattern(r"d\s*$", regex));
        assert_eq!(hits[0].bytes, ByteOffset(2)..ByteOffset(3));
    }
}
