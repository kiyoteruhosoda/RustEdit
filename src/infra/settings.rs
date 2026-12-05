//! Persisted application settings (R-5).
//!
//! Everything the user configures through the UI — window geometry, display
//! toggles, the default encoding, export defaults, recently opened files and
//! (optionally) the tab layout — is written to a single JSON document so a
//! restart resumes where the previous session left off.
//!
//! The document is deliberately made of plain scalars and strings rather than
//! the UI's own enums: presentation types live in the binary crate, and this
//! module must not depend on them. The UI maps to and from these values.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{error::LogViewError, types::FileEncoding};

/// How many entries the "recently used" list keeps.
pub const MAX_RECENT_FILES: usize = 12;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowSettings {
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

impl Default for WindowSettings {
    fn default() -> Self {
        Self {
            width: 1280.0,
            height: 800.0,
            maximized: false,
        }
    }
}

impl WindowSettings {
    /// Reject geometry that would open the window off-screen or invisibly
    /// small — a corrupted or hand-edited settings file must not make the
    /// app unusable.
    pub fn sanitized(&self) -> WindowSettings {
        const MIN: f32 = 480.0;
        const MAX: f32 = 16_384.0;
        WindowSettings {
            width: if self.width.is_finite() {
                self.width.clamp(MIN, MAX)
            } else {
                WindowSettings::default().width
            },
            height: if self.height.is_finite() {
                self.height.clamp(MIN, MAX)
            } else {
                WindowSettings::default().height
            },
            maximized: self.maximized,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
#[expect(clippy::struct_excessive_bools, reason = "legacy")]
pub struct ViewSettingsDto {
    pub show_newline_symbols: bool,
    pub show_whitespace: bool,
    pub show_control_chars: bool,
    pub show_non_printable: bool,
    /// `always` | `focused` | `minimal`
    pub badge_density: String,
    /// `adaptive` | `warm` | `cool`
    pub badge_palette: String,
    /// `wrapped` | `nowrap`
    pub line_display_mode: String,
    /// Monospace / body font size in points (R-8).
    pub font_size: f32,
    /// `system` | `dark` | `light`
    pub theme: String,
    /// Wrap column count in Wrapped mode; `0` means "use the panel width".
    pub wrap_columns: u32,
}

impl Default for ViewSettingsDto {
    fn default() -> Self {
        Self {
            show_newline_symbols: false,
            show_whitespace: false,
            show_control_chars: false,
            show_non_printable: true,
            badge_density: "always".into(),
            badge_palette: "adaptive".into(),
            line_display_mode: "nowrap".into(),
            font_size: DEFAULT_FONT_SIZE,
            theme: "system".into(),
            wrap_columns: 0,
        }
    }
}

/// Default UI font size, and the range the View menu allows. Anything
/// outside it makes the app unreadable or unusable, so a hand-edited
/// settings file is clamped rather than obeyed.
pub const DEFAULT_FONT_SIZE: f32 = 14.0;
pub const MIN_FONT_SIZE: f32 = 8.0;
pub const MAX_FONT_SIZE: f32 = 32.0;

impl ViewSettingsDto {
    /// Font size clamped into the usable range (a corrupt document must not
    /// produce a 0 pt or 4000 pt UI).
    pub fn sanitized_font_size(&self) -> f32 {
        if self.font_size.is_finite() {
            self.font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE)
        } else {
            DEFAULT_FONT_SIZE
        }
    }
}

/// One remembered search (R-8). Stored with its modifiers so re-running a
/// past search reproduces it exactly, not just its text.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
#[expect(clippy::struct_excessive_bools, reason = "legacy")]
pub struct SearchHistoryEntry {
    pub pattern: String,
    /// `true` when the pattern was run as a regex rather than a literal.
    pub regex: bool,
    pub case_sensitive: bool,
    pub whole_word: bool,
    /// `true` when the search selected the NON-matching lines.
    pub exclude: bool,
}

impl SearchHistoryEntry {
    /// One-line description for the history menu.
    pub fn label(&self) -> String {
        let mut flags = Vec::new();
        if self.regex {
            flags.push("re");
        }
        if self.case_sensitive {
            flags.push("Aa");
        }
        if self.whole_word {
            flags.push("word");
        }
        if self.exclude {
            flags.push("NOT");
        }
        if flags.is_empty() {
            self.pattern.clone()
        } else {
            format!("{}  ({})", self.pattern, flags.join(", "))
        }
    }

    /// Same search, ignoring when it was run.
    pub fn same_search(&self, other: &Self) -> bool {
        self == other
    }
}

/// How many searches the history keeps.
pub const MAX_SEARCH_HISTORY: usize = 20;

/// Move `entry` to the front of `history`, de-duplicated and capped (R-8).
/// Empty patterns are not remembered — "run with an empty box" is not a
/// search anyone wants to replay.
///
/// A free function rather than a method on [`AppSettings`] because the search
/// panel keeps the live copy of the list and the settings document only the
/// persisted one; both must apply exactly the same rule.
pub fn remember_search_in(history: &mut Vec<SearchHistoryEntry>, entry: SearchHistoryEntry) {
    if entry.pattern.trim().is_empty() {
        return;
    }
    history.retain(|e| !e.same_search(&entry));
    history.insert(0, entry);
    history.truncate(MAX_SEARCH_HISTORY);
}

/// One user-defined highlight pattern (R-8). Colours are palette slots
/// rather than RGB so the same document renders sensibly in both themes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HighlightPatternDto {
    pub pattern: String,
    pub regex: bool,
    pub case_sensitive: bool,
    /// Index into the highlight palette.
    pub color: u8,
    pub enabled: bool,
}

impl Default for HighlightPatternDto {
    fn default() -> Self {
        Self {
            pattern: String::new(),
            regex: false,
            case_sensitive: false,
            color: 0,
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportDefaults {
    /// `text` | `csv` | `tsv` | `jsonl` | `project`
    pub format: String,
    /// `utf8` | `utf8bom` | `cp932`
    pub encoding: String,
}

impl Default for ExportDefaults {
    fn default() -> Self {
        Self {
            format: "text".into(),
            encoding: "utf8".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub window: WindowSettings,
    pub view: ViewSettingsDto,
    pub default_encoding: Option<FileEncoding>,
    pub export: ExportDefaults,
    /// Most recently opened first.
    pub recent_files: Vec<PathBuf>,
    /// Files that were open when the session ended, in tab order.
    pub open_tabs: Vec<PathBuf>,
    /// Whether to reopen `open_tabs` on the next launch.
    pub restore_tabs: bool,
    /// Most recently run searches, newest first (R-8).
    pub search_history: Vec<SearchHistoryEntry>,
    /// User-defined highlight patterns (R-8).
    pub highlight_patterns: Vec<HighlightPatternDto>,
}

impl AppSettings {
    /// Move `path` to the front of the recent list, de-duplicated and capped.
    pub fn touch_recent(&mut self, path: &Path) {
        self.recent_files.retain(|p| p != path);
        self.recent_files.insert(0, path.to_path_buf());
        self.recent_files.truncate(MAX_RECENT_FILES);
    }

    /// Drop entries whose file no longer exists, so the menu never offers a
    /// dead path.
    pub fn prune_missing_recents(&mut self) {
        self.recent_files.retain(|p| p.exists());
    }

    /// See [`remember_search_in`].
    pub fn remember_search(&mut self, entry: SearchHistoryEntry) {
        remember_search_in(&mut self.search_history, entry);
    }
}

/// Reads and writes [`AppSettings`] as JSON.
pub struct SettingsRepository {
    path: PathBuf,
}

impl SettingsRepository {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Load settings, falling back to defaults.
    ///
    /// A missing file is the first-run case, and a corrupt one must not stop
    /// the app from starting — either way the user gets defaults rather than
    /// an error dialog.
    pub fn load(&self) -> AppSettings {
        let Ok(bytes) = std::fs::read(&self.path) else {
            return AppSettings::default();
        };
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    /// Write settings atomically so a crash mid-write cannot leave an
    /// unparsable document behind.
    pub fn save(&self, settings: &AppSettings) -> Result<(), LogViewError> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let bytes = serde_json::to_vec_pretty(settings)
            .map_err(|e| LogViewError::Encoding(format!("settings serialize error: {e}")))?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_yields_defaults() {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = SettingsRepository::new(dir.path().join("settings.json"));
        assert_eq!(repo.load(), AppSettings::default());
    }

    #[test]
    fn corrupt_file_yields_defaults_instead_of_failing_startup() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, b"{ not json").unwrap();
        assert_eq!(SettingsRepository::new(path).load(), AppSettings::default());
    }

    #[test]
    fn round_trips_through_disk() {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = SettingsRepository::new(dir.path().join("nested").join("settings.json"));
        let mut s = AppSettings::default();
        s.window.width = 1000.0;
        s.view.show_whitespace = true;
        s.default_encoding = Some(FileEncoding::EucJp);
        s.export.encoding = "cp932".into();
        s.touch_recent(Path::new("/logs/a.log"));
        repo.save(&s).unwrap();
        assert_eq!(repo.load(), s);
    }

    #[test]
    fn partial_document_keeps_defaults_for_absent_fields() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, br#"{"view":{"show_whitespace":true}}"#).unwrap();
        let loaded = SettingsRepository::new(path).load();
        assert!(loaded.view.show_whitespace);
        assert!(
            loaded.view.show_non_printable,
            "absent fields must keep their default"
        );
        assert_eq!(loaded.window, WindowSettings::default());
    }

    #[test]
    fn recent_files_are_deduplicated_and_capped() {
        let mut s = AppSettings::default();
        for i in 0..(MAX_RECENT_FILES + 5) {
            s.touch_recent(Path::new(&format!("/logs/{i}.log")));
        }
        assert_eq!(s.recent_files.len(), MAX_RECENT_FILES);
        // Re-touching an existing entry moves it to the front, not duplicates.
        let existing = s.recent_files[3].clone();
        s.touch_recent(&existing);
        assert_eq!(s.recent_files[0], existing);
        assert_eq!(s.recent_files.len(), MAX_RECENT_FILES);
    }

    #[test]
    fn search_history_is_deduplicated_and_capped() {
        let mut s = AppSettings::default();
        for i in 0..(MAX_SEARCH_HISTORY + 5) {
            s.remember_search(SearchHistoryEntry {
                pattern: format!("p{i}"),
                ..Default::default()
            });
        }
        assert_eq!(s.search_history.len(), MAX_SEARCH_HISTORY);
        let existing = s.search_history[3].clone();
        s.remember_search(existing.clone());
        assert_eq!(s.search_history[0], existing);
        assert_eq!(s.search_history.len(), MAX_SEARCH_HISTORY);
    }

    #[test]
    fn an_empty_search_is_not_remembered() {
        let mut s = AppSettings::default();
        s.remember_search(SearchHistoryEntry {
            pattern: "  ".into(),
            ..Default::default()
        });
        assert!(s.search_history.is_empty());
    }

    #[test]
    fn the_same_text_with_different_modifiers_is_a_different_search() {
        let mut s = AppSettings::default();
        s.remember_search(SearchHistoryEntry {
            pattern: "err".into(),
            ..Default::default()
        });
        s.remember_search(SearchHistoryEntry {
            pattern: "err".into(),
            whole_word: true,
            ..Default::default()
        });
        assert_eq!(s.search_history.len(), 2);
    }

    #[test]
    fn font_size_is_clamped_into_the_usable_range() {
        let mut dto = ViewSettingsDto {
            font_size: 0.0,
            ..Default::default()
        };
        assert_eq!(dto.sanitized_font_size(), MIN_FONT_SIZE);
        dto.font_size = f32::NAN;
        assert_eq!(dto.sanitized_font_size(), DEFAULT_FONT_SIZE);
        dto.font_size = 14.0;
        assert_eq!(dto.sanitized_font_size(), 14.0);
    }

    #[test]
    fn window_geometry_is_clamped_to_something_usable() {
        let w = WindowSettings {
            width: 1.0,
            height: f32::NAN,
            maximized: true,
        }
        .sanitized();
        assert!(w.width >= 480.0);
        assert_eq!(w.height, WindowSettings::default().height);
        assert!(w.maximized);
    }
}
