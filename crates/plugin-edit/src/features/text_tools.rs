//! Whole-text transformations. Shows how little a command plugin needs: a list
//! of commands and a function from text to text.

use desk_shell::{CONTEXT_MENU, CommandSpec, Cx, Plugin, PluginInfo};
use desk_ui::icons;

use crate::document::TextDocument;

/// Apply `f` to each line, keeping line endings where they were.
fn map_lines(text: &str, mut f: impl FnMut(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        out.push_str(&f(body));
        out.push_str(&line[body.len()..]);
    }
    out
}

/// Drop lines that are empty or only blanks (full-width spaces and tabs
/// too). Each kept line keeps its own line ending, so LF, CRLF and a mix of
/// both come out as they went in.
pub fn remove_empty_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\r', '\n']);
        if !body.trim().is_empty() {
            out.push_str(line);
        }
    }
    out
}

pub fn trim_trailing(text: &str) -> String {
    map_lines(text, |line| line.trim_end().to_string())
}

/// The line ending the text mostly uses, and whether it ended with one.
fn parts(text: &str) -> (Vec<&str>, &'static str, bool) {
    let ending = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let lines: Vec<&str> = text.lines().collect();
    (lines, ending, text.ends_with('\n'))
}

fn join(lines: &[&str], ending: &str, trailing: bool) -> String {
    let mut out = lines.join(ending);
    if trailing {
        out.push_str(ending);
    }
    out
}

pub fn sort_lines(text: &str) -> String {
    let (mut lines, ending, trailing) = parts(text);
    lines.sort_unstable();
    join(&lines, ending, trailing)
}

/// Keep the first of each repeated line, wherever the repeats are.
pub fn unique_lines(text: &str) -> String {
    let (lines, ending, trailing) = parts(text);
    let mut seen = std::collections::HashSet::new();
    let kept: Vec<&str> = lines.into_iter().filter(|l| seen.insert(*l)).collect();
    join(&kept, ending, trailing)
}

/// Id, title, toolbar icon, what it does to the text.
type Tool = (&'static str, &'static str, &'static str, fn(&str) -> String);

const TOOLS: [Tool; 6] = [
    ("text.sort", "Sort lines", icons::SORT_ASCENDING, sort_lines),
    (
        "text.unique",
        "Remove duplicate lines",
        icons::LIST_DASHES,
        unique_lines,
    ),
    (
        "text.remove_empty",
        "Remove empty lines",
        icons::ROWS,
        remove_empty_lines,
    ),
    (
        "text.trim",
        "Trim trailing spaces",
        icons::ERASER,
        trim_trailing,
    ),
    // No picture says "upper case" better than the letters.
    ("text.upper", "UPPERCASE", "AB", |t| t.to_uppercase()),
    ("text.lower", "lowercase", "ab", |t| t.to_lowercase()),
];

#[derive(Default)]
pub struct TextToolsPlugin;

impl TextToolsPlugin {
    pub fn new() -> Self {
        Self
    }
}

impl Plugin for TextToolsPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "text-tools",
            name: "Text tools",
            description: "Adds a Tools menu: sort, remove duplicate or empty lines, trim, change case.",
            default_enabled: true,
            required: false,
        }
    }

    fn commands(&self) -> Vec<CommandSpec> {
        let mut commands: Vec<CommandSpec> = TOOLS
            .iter()
            .map(|(id, title, icon, _)| {
                CommandSpec::new(*id, *title)
                    .menu("Tools/Text")
                    .icon(icon)
                    .on_toolbar()
            })
            .collect();
        commands.push(CommandSpec::new("text.context.upper", "UPPERCASE").menu(CONTEXT_MENU));
        commands.push(CommandSpec::new("text.context.lower", "lowercase").menu(CONTEXT_MENU));
        commands
    }

    fn applies(&self, _id: &str, cx: &mut Cx<'_>) -> bool {
        cx.document::<TextDocument>().is_some()
    }

    /// On the selection if there is one, otherwise on the whole document.
    fn run_command(&mut self, id: &str, cx: &mut Cx<'_>) {
        let id = match id {
            "text.context.upper" => "text.upper",
            "text.context.lower" => "text.lower",
            other => other,
        };
        let Some((_, _, _, tool)) = TOOLS.iter().find(|(tool_id, _, _, _)| *tool_id == id) else {
            return;
        };
        let Some(doc) = cx.document::<TextDocument>() else {
            return;
        };
        match doc.view().selected_text() {
            Some(selected) => doc.replace_selection(&tool(&selected)),
            None => {
                let text = doc.view().document().to_string();
                doc.replace_all_text(&tool(&text));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_tools_keep_the_ending_style() {
        assert_eq!(sort_lines("b\r\na\r\n"), "a\r\nb\r\n");
        assert_eq!(sort_lines("b\na"), "a\nb");
        assert_eq!(unique_lines("a\nb\na\n"), "a\nb\n");
        assert_eq!(trim_trailing("a  \r\nb\t\nc "), "a\r\nb\nc");
    }

    #[test]
    fn empty_lines_go_whatever_the_line_endings() {
        // LF.
        assert_eq!(remove_empty_lines("a\n\nb\n\n\nc\n"), "a\nb\nc\n");
        // CRLF.
        assert_eq!(remove_empty_lines("a\r\n\r\nb\r\n"), "a\r\nb\r\n");
        // Both in one file: each line keeps its own.
        assert_eq!(remove_empty_lines("a\r\n\nb\n\r\nc\r\n"), "a\r\nb\nc\r\n");
        // Blank-only lines count as empty, full-width spaces included.
        assert_eq!(remove_empty_lines("a\n  \t\n\u{3000}\r\nb"), "a\nb");
        // A last line without a line break stays as it is.
        assert_eq!(remove_empty_lines("\n\na\nb"), "a\nb");
        assert_eq!(remove_empty_lines("\n\r\n  "), "");
        // Lines with text are untouched, leading spaces included.
        assert_eq!(remove_empty_lines("  a \n\n日本語\n"), "  a \n日本語\n");
    }

    #[test]
    fn empty_text_stays_empty() {
        for (_, _, _, tool) in TOOLS {
            assert_eq!(tool(""), "");
        }
    }
}
