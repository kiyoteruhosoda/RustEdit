//! Mapping between the persisted [`AppSettings`] document and the live UI
//! state (R-5).
//!
//! The document deliberately speaks in strings and scalars so `infra` stays
//! free of presentation types; this is the single place that knows how those
//! spellings correspond to the UI enums. Unknown spellings fall back to the
//! default rather than failing, so a settings file written by a newer build
//! degrades gracefully.

use std::path::PathBuf;

use rust_log_view::infra::settings::{AppSettings, SettingsRepository, ViewSettingsDto};
use rust_log_view::types::{ExportEncoding, ExportFormat};

use crate::app::{
    AppState, AppearanceSettings, BadgeDensity, BadgePalette, LineDisplayMode, ThemeMode,
};

/// Location of the settings document, alongside the index cache.
pub fn settings_path() -> PathBuf {
    config_dir().join("settings.json")
}

pub fn repository() -> SettingsRepository {
    SettingsRepository::new(settings_path())
}

fn config_dir() -> PathBuf {
    let base = std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            std::env::var("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(".local")
                .join("share")
        });
    base.join("RustLogView")
}

// ── enum ↔ string ────────────────────────────────────────────────────────────

pub fn badge_density_from(s: &str) -> BadgeDensity {
    match s {
        "focused" => BadgeDensity::FocusedLineEmphasis,
        "minimal" => BadgeDensity::Minimal,
        _ => BadgeDensity::AlwaysVisible,
    }
}

pub fn badge_density_to(v: BadgeDensity) -> &'static str {
    match v {
        BadgeDensity::AlwaysVisible => "always",
        BadgeDensity::FocusedLineEmphasis => "focused",
        BadgeDensity::Minimal => "minimal",
    }
}

pub fn badge_palette_from(s: &str) -> BadgePalette {
    match s {
        "warm" => BadgePalette::Warm,
        "cool" => BadgePalette::Cool,
        _ => BadgePalette::Adaptive,
    }
}

pub fn badge_palette_to(v: BadgePalette) -> &'static str {
    match v {
        BadgePalette::Adaptive => "adaptive",
        BadgePalette::Warm => "warm",
        BadgePalette::Cool => "cool",
    }
}

pub fn line_display_from(s: &str) -> LineDisplayMode {
    match s {
        "wrapped" => LineDisplayMode::Wrapped,
        _ => LineDisplayMode::NoWrap,
    }
}

pub fn line_display_to(v: LineDisplayMode) -> &'static str {
    match v {
        LineDisplayMode::Wrapped => "wrapped",
        LineDisplayMode::NoWrap => "nowrap",
    }
}

pub fn theme_from(s: &str) -> ThemeMode {
    match s {
        "dark" => ThemeMode::Dark,
        "light" => ThemeMode::Light,
        _ => ThemeMode::System,
    }
}

pub fn theme_to(v: ThemeMode) -> &'static str {
    match v {
        ThemeMode::System => "system",
        ThemeMode::Dark => "dark",
        ThemeMode::Light => "light",
    }
}

pub fn export_format_from(s: &str) -> ExportFormat {
    match s {
        "csv" => ExportFormat::Csv,
        "tsv" => ExportFormat::Tsv,
        "jsonl" => ExportFormat::JsonLines,
        "project" => ExportFormat::Project,
        _ => ExportFormat::PlainText,
    }
}

pub fn export_format_to(v: ExportFormat) -> &'static str {
    match v {
        ExportFormat::PlainText => "text",
        ExportFormat::Csv => "csv",
        ExportFormat::Tsv => "tsv",
        ExportFormat::JsonLines => "jsonl",
        ExportFormat::Project => "project",
    }
}

pub fn export_encoding_from(s: &str) -> ExportEncoding {
    match s {
        "utf8bom" => ExportEncoding::Utf8Bom,
        "cp932" => ExportEncoding::Cp932,
        _ => ExportEncoding::Utf8,
    }
}

pub fn export_encoding_to(v: ExportEncoding) -> &'static str {
    match v {
        ExportEncoding::Utf8 => "utf8",
        ExportEncoding::Utf8Bom => "utf8bom",
        ExportEncoding::Cp932 => "cp932",
    }
}

// ── apply / collect ──────────────────────────────────────────────────────────

/// Push the persisted display toggles into the live state.
pub fn apply_view_settings(state: &mut AppState, dto: &ViewSettingsDto) {
    state.render_config.show_newline_symbols = dto.show_newline_symbols;
    state.render_config.show_whitespace = dto.show_whitespace;
    state.render_config.show_control_chars = dto.show_control_chars;
    state.view_settings.show_non_printable = dto.show_non_printable;
    state.view_settings.badge_density = badge_density_from(&dto.badge_density);
    state.view_settings.badge_palette = badge_palette_from(&dto.badge_palette);
    state.line_display_mode = line_display_from(&dto.line_display_mode);
    state.appearance = AppearanceSettings {
        font_size: dto.sanitized_font_size(),
        theme: theme_from(&dto.theme),
        wrap_columns: dto.wrap_columns.min(MAX_WRAP_COLUMNS),
    };
}

/// Upper bound on the wrap column count. A wrap width wider than any
/// plausible window is the same as "no wrapping", and an unbounded value
/// from a hand-edited file would produce an absurd layout width.
pub const MAX_WRAP_COLUMNS: u32 = 1000;

/// Snapshot the live display toggles for persistence.
pub fn collect_view_settings(state: &AppState) -> ViewSettingsDto {
    ViewSettingsDto {
        show_newline_symbols: state.render_config.show_newline_symbols,
        show_whitespace: state.render_config.show_whitespace,
        show_control_chars: state.render_config.show_control_chars,
        show_non_printable: state.view_settings.show_non_printable,
        badge_density: badge_density_to(state.view_settings.badge_density).into(),
        badge_palette: badge_palette_to(state.view_settings.badge_palette).into(),
        line_display_mode: line_display_to(state.line_display_mode).into(),
        font_size: state.appearance.font_size,
        theme: theme_to(state.appearance.theme).into(),
        wrap_columns: state.appearance.wrap_columns,
    }
}

/// Tab paths in tab order, for session restore.
pub fn collect_open_tabs(state: &AppState) -> Vec<PathBuf> {
    state
        .open_files
        .iter()
        .map(|f| f.domain.log_file.path.clone())
        .collect()
}

/// Fold the live state into `settings`, leaving fields this module does not
/// own (window geometry, restore flag) untouched.
pub fn collect_into(state: &AppState, settings: &mut AppSettings) {
    settings.view = collect_view_settings(state);
    settings.open_tabs = collect_open_tabs(state);
    settings.highlight_patterns = state.highlight_patterns.clone();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enum_spellings_round_trip() {
        for v in [
            BadgeDensity::AlwaysVisible,
            BadgeDensity::FocusedLineEmphasis,
            BadgeDensity::Minimal,
        ] {
            assert_eq!(badge_density_from(badge_density_to(v)), v);
        }
        for v in [
            BadgePalette::Adaptive,
            BadgePalette::Warm,
            BadgePalette::Cool,
        ] {
            assert_eq!(badge_palette_from(badge_palette_to(v)), v);
        }
        for v in [LineDisplayMode::Wrapped, LineDisplayMode::NoWrap] {
            assert_eq!(line_display_from(line_display_to(v)), v);
        }
        for v in ThemeMode::all() {
            assert_eq!(theme_from(theme_to(*v)), *v);
        }
        for v in [
            ExportFormat::PlainText,
            ExportFormat::Csv,
            ExportFormat::Tsv,
            ExportFormat::JsonLines,
            ExportFormat::Project,
        ] {
            assert_eq!(export_format_from(export_format_to(v)), v);
        }
        for v in ExportEncoding::all() {
            assert_eq!(export_encoding_from(export_encoding_to(*v)), *v);
        }
    }

    #[test]
    fn appearance_survives_a_round_trip_through_the_dto() {
        let mut state = AppState::new();
        state.appearance = AppearanceSettings {
            font_size: 17.5,
            theme: ThemeMode::Light,
            wrap_columns: 120,
        };
        let dto = collect_view_settings(&state);
        let mut restored = AppState::new();
        apply_view_settings(&mut restored, &dto);
        assert_eq!(restored.appearance, state.appearance);
    }

    #[test]
    fn a_corrupt_appearance_document_is_clamped_rather_than_obeyed() {
        let dto = ViewSettingsDto {
            font_size: 4000.0,
            wrap_columns: u32::MAX,
            theme: "from-the-future".into(),
            ..ViewSettingsDto::default()
        };
        let mut state = AppState::new();
        apply_view_settings(&mut state, &dto);
        assert_eq!(
            state.appearance.font_size,
            rust_log_view::infra::settings::MAX_FONT_SIZE
        );
        assert_eq!(state.appearance.wrap_columns, MAX_WRAP_COLUMNS);
        assert_eq!(state.appearance.theme, ThemeMode::System);
    }

    #[test]
    fn unknown_spellings_fall_back_to_defaults() {
        assert_eq!(
            badge_density_from("from-the-future"),
            BadgeDensity::AlwaysVisible
        );
        assert_eq!(export_encoding_from("ebcdic"), ExportEncoding::Utf8);
        assert_eq!(export_format_from("parquet"), ExportFormat::PlainText);
    }

    #[test]
    fn view_settings_survive_a_round_trip_through_the_dto() {
        let mut state = AppState::new();
        state.render_config.show_whitespace = true;
        state.render_config.show_control_chars = true;
        state.view_settings.show_non_printable = false;
        state.view_settings.badge_density = BadgeDensity::Minimal;
        state.view_settings.badge_palette = BadgePalette::Cool;
        state.line_display_mode = LineDisplayMode::Wrapped;

        let dto = collect_view_settings(&state);
        let mut restored = AppState::new();
        apply_view_settings(&mut restored, &dto);

        assert!(restored.render_config.show_whitespace);
        assert!(restored.render_config.show_control_chars);
        assert!(!restored.view_settings.show_non_printable);
        assert_eq!(restored.view_settings.badge_density, BadgeDensity::Minimal);
        assert_eq!(restored.view_settings.badge_palette, BadgePalette::Cool);
        assert_eq!(restored.line_display_mode, LineDisplayMode::Wrapped);
    }
}
