//! Single-source-of-truth registry for user-facing commands.
//!
//! Each entry pairs a stable `id` (matched by `execute_unified_command`)
//! with a human-readable `title`, a category, and an optional shortcut
//! description shown in the palette. The same entries drive the
//! command palette list and the keyboard shortcut handler — so the
//! Sakura/VSCode-style palette and the keybindings can never drift out
//! of sync.
//!
//! The actual command execution logic stays in
//! `RustLogViewApp::execute_unified_command`; the registry only
//! describes the catalogue.

use eframe::egui;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommandCategory {
    View,
    Search,
    Filter,
    File,
    Tab,
    Navigation,
}

impl CommandCategory {
    pub fn label(self) -> &'static str {
        match self {
            CommandCategory::View => "View",
            CommandCategory::Search => "Search",
            CommandCategory::Filter => "Filter",
            CommandCategory::File => "File",
            CommandCategory::Tab => "Tab",
            CommandCategory::Navigation => "Navigation",
        }
    }
}

/// Compact shortcut spec carrying only what the palette renders ("Ctrl+L"
/// etc.) and what the shortcut handler matches against egui input. Kept
/// `Copy` so the registry can stay a `&'static [Command]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub key: egui::Key,
    pub command: bool,
    pub shift: bool,
    pub display: &'static str,
}

impl Shortcut {
    pub const fn cmd(key: egui::Key, display: &'static str) -> Self {
        Self {
            key,
            command: true,
            shift: false,
            display,
        }
    }

    pub const fn cmd_shift(key: egui::Key, display: &'static str) -> Self {
        Self {
            key,
            command: true,
            shift: true,
            display,
        }
    }

    pub const fn plain(key: egui::Key, display: &'static str) -> Self {
        Self {
            key,
            command: false,
            shift: false,
            display,
        }
    }

    pub const fn shift(key: egui::Key, display: &'static str) -> Self {
        Self {
            key,
            command: false,
            shift: true,
            display,
        }
    }

    /// Did egui see this exact chord pressed this frame?
    ///
    /// Modifiers are checked **before** the key lookup so that:
    /// (a) the cheaper modifier comparison short-circuits when the key
    ///     happens to be down with the wrong chord (e.g. Ctrl+Shift+F
    ///     while iterating the Ctrl+F entry), and
    /// (b) we never depend on the egui `key_pressed` implementation
    ///     being non-consuming — even if a future version started
    ///     consuming on lookup, an earlier modifier mismatch would
    ///     skip the lookup entirely.
    ///
    /// `i.modifiers.command` collapses Cmd/Ctrl across platforms; the
    /// equality check naturally distinguishes "Ctrl+F" (shift=false)
    /// from "Ctrl+Shift+F" (shift=true) — the more specific chord wins
    /// because the `false == true` arm short-circuits first.
    pub fn pressed(&self, ctx: &egui::Context) -> bool {
        ctx.input(|i| {
            i.modifiers.command == self.command
                && i.modifiers.shift == self.shift
                && i.key_pressed(self.key)
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Command {
    pub id: &'static str,
    pub title: &'static str,
    pub category: CommandCategory,
    pub shortcut: Option<Shortcut>,
}

/// All user-facing commands the UI exposes. Adding a new command is
/// a one-line append here; the palette / keybinding handler / fuzzy
/// matcher all pick it up automatically.
pub const COMMANDS: &[Command] = &[
    Command {
        id: "view.log",
        title: "Show Log",
        category: CommandCategory::View,
        shortcut: Some(Shortcut::cmd(egui::Key::Num1, "Ctrl+1")),
    },
    Command {
        id: "view.search",
        title: "Show Results",
        category: CommandCategory::View,
        shortcut: Some(Shortcut::cmd(egui::Key::Num2, "Ctrl+2")),
    },
    Command {
        id: "view.table",
        title: "Show Table",
        category: CommandCategory::View,
        shortcut: Some(Shortcut::cmd(egui::Key::Num3, "Ctrl+3")),
    },
    Command {
        id: "search.next",
        title: "Find Next Match",
        category: CommandCategory::Search,
        shortcut: Some(Shortcut::plain(egui::Key::G, "G")),
    },
    Command {
        id: "search.prev",
        title: "Find Previous Match",
        category: CommandCategory::Search,
        shortcut: Some(Shortcut::shift(egui::Key::G, "Shift+G")),
    },
    Command {
        id: "search.cancel",
        title: "Cancel Running Search / DSL",
        category: CommandCategory::Search,
        shortcut: Some(Shortcut::plain(egui::Key::Escape, "Esc")),
    },
    Command {
        id: "find.next_hidden_bytes",
        title: "Find Next Line With Hidden Bytes",
        category: CommandCategory::Search,
        shortcut: Some(Shortcut::plain(egui::Key::F8, "F8")),
    },
    Command {
        id: "search.focus",
        title: "Find in File",
        category: CommandCategory::Search,
        shortcut: Some(Shortcut::cmd(egui::Key::F, "Ctrl+F")),
    },
    Command {
        id: "filter.apply",
        title: "Run Search",
        category: CommandCategory::Filter,
        shortcut: None,
    },
    Command {
        id: "filter.undo",
        title: "Undo Last Filter Stage",
        category: CommandCategory::Filter,
        shortcut: None,
    },
    Command {
        id: "dsl.execute",
        title: "Run DSL Query",
        category: CommandCategory::Filter,
        shortcut: Some(Shortcut::cmd_shift(egui::Key::F, "Ctrl+Shift+F")),
    },
    Command {
        id: "log.jump",
        title: "Go to Line…",
        category: CommandCategory::Navigation,
        shortcut: Some(Shortcut::cmd(egui::Key::L, "Ctrl+L")),
    },
    Command {
        id: "bookmark.toggle",
        title: "Toggle Bookmark on Current Line",
        category: CommandCategory::Navigation,
        shortcut: Some(Shortcut::cmd(egui::Key::B, "Ctrl+B")),
    },
    Command {
        id: "bookmark.next",
        title: "Go to Next Bookmark",
        category: CommandCategory::Navigation,
        shortcut: Some(Shortcut::plain(egui::Key::F2, "F2")),
    },
    Command {
        id: "bookmark.prev",
        title: "Go to Previous Bookmark",
        category: CommandCategory::Navigation,
        shortcut: Some(Shortcut::shift(egui::Key::F2, "Shift+F2")),
    },
    Command {
        id: "bookmark.clear",
        title: "Clear All Bookmarks",
        category: CommandCategory::Navigation,
        shortcut: None,
    },
    Command {
        id: "project.save",
        title: "Save log project (.rlvp)…",
        category: CommandCategory::File,
        shortcut: None,
    },
    Command {
        id: "file.reopen_encoding",
        title: "Reopen With Selected Encoding",
        category: CommandCategory::File,
        shortcut: None,
    },
    Command {
        id: "file.follow_tail",
        title: "Toggle Follow Tail (tail -f)",
        category: CommandCategory::File,
        shortcut: Some(Shortcut::cmd(egui::Key::T, "Ctrl+T")),
    },
];

/// Fuzzy-rank `COMMANDS` against `query`. An empty query returns the
/// full registry in declaration order. The matcher is deliberately
/// simple: case-insensitive substring on `title` first, then on `id`.
/// Items whose title starts with the query rank first, then containment,
/// then id-only matches.
pub fn fuzzy_filter(query: &str) -> Vec<&'static Command> {
    if query.trim().is_empty() {
        return COMMANDS.iter().collect();
    }
    let q = query.trim().to_lowercase();
    let mut scored: Vec<(u32, &Command)> = COMMANDS
        .iter()
        .filter_map(|c| {
            let title = c.title.to_lowercase();
            let id = c.id.to_lowercase();
            if title.starts_with(&q) {
                Some((0, c))
            } else if title.contains(&q) {
                Some((1, c))
            } else if id.contains(&q) {
                Some((2, c))
            } else {
                None
            }
        })
        .collect();
    scored.sort_by_key(|(rank, _)| *rank);
    scored.into_iter().map(|(_, c)| c).collect()
}

/// Which menu a command belongs in.
pub fn menu_of(category: CommandCategory) -> &'static str {
    match category {
        CommandCategory::View => "View",
        CommandCategory::File => "File",
        CommandCategory::Search | CommandCategory::Filter | CommandCategory::Navigation => "Search",
        CommandCategory::Tab => "View",
    }
}

/// May this command's shortcut fire while a text widget has keyboard
/// focus? Only modifier chords (Ctrl/Cmd+…) are allowed there — plain
/// keys like `G` or `Esc` belong to the text field the user is typing in.
pub fn allowed_during_text_input(cmd: &Command) -> bool {
    cmd.shortcut.map(|s| s.command).unwrap_or(false)
}

/// Find the command whose shortcut fired this frame, if any. Used by
/// the keybinding handler so all matching lives in one place.
pub fn shortcut_fired(ctx: &egui::Context) -> Option<&'static Command> {
    COMMANDS
        .iter()
        .find(|c| c.shortcut.map(|s| s.pressed(ctx)).unwrap_or(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_query_returns_full_registry() {
        let all = fuzzy_filter("");
        assert_eq!(all.len(), COMMANDS.len());
    }

    #[test]
    fn fuzzy_filter_prefers_title_prefix_then_substring() {
        let hits = fuzzy_filter("find");
        assert!(!hits.is_empty(), "expected at least one match for 'find'");
        // "Find Next Match" / "Find Previous Match" both start with "Find".
        assert!(hits[0].title.to_lowercase().starts_with("find"));
    }

    #[test]
    fn fuzzy_filter_can_match_id_when_title_doesnt() {
        // "log.jump" → title is "Go to Line…". An "id" search for it should
        // still find it via the id fallback.
        let hits = fuzzy_filter("log.jump");
        assert!(hits.iter().any(|c| c.id == "log.jump"));
    }

    #[test]
    fn every_command_has_unique_id() {
        let mut ids: Vec<&str> = COMMANDS.iter().map(|c| c.id).collect();
        ids.sort_unstable();
        let total = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), total, "duplicate command id in registry");
    }

    /// No two commands may share the exact (key, command, shift)
    /// triple. Without this invariant `shortcut_fired` would return the
    /// first registration (declaration order), silently shadowing
    /// later entries — exactly the failure mode flagged in the
    /// `Ctrl+Shift+F` review.
    #[test]
    fn registry_has_no_chord_collisions() {
        let mut chords: Vec<(egui::Key, bool, bool)> = COMMANDS
            .iter()
            .filter_map(|c| c.shortcut.map(|s| (s.key, s.command, s.shift)))
            .collect();
        chords.sort_by_key(|c| (format!("{:?}", c.0), c.1, c.2));
        let total = chords.len();
        chords.dedup();
        assert_eq!(
            chords.len(),
            total,
            "two commands share an identical (key, command, shift) chord"
        );
    }

    /// The pressed predicate must positively discriminate
    /// `Ctrl/Cmd+Shift+F` from `Ctrl/Cmd+F`: one chord can match at
    /// most one entry. Tests the *modifier comparison*, not the egui
    /// `key_pressed` event lookup — the latter requires a live
    /// `egui::Context`.
    #[test]
    fn shift_modifier_disambiguates_overlapping_keys() {
        let plain = Shortcut::cmd(egui::Key::F, "Ctrl+F");
        let with_shift = Shortcut::cmd_shift(egui::Key::F, "Ctrl+Shift+F");
        // Same key, but `shift` differs → these are distinct chords.
        assert_ne!(
            (plain.key, plain.command, plain.shift),
            (with_shift.key, with_shift.command, with_shift.shift),
        );
    }
}
