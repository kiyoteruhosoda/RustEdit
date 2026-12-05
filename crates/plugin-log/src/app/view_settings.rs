//! How a file is shown: the active view, line display, table source, badges, theme and appearance.

// ── Per-file view selection ──────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ActiveView {
    LogView,
    SearchResults,
    /// Table view: schema-aware columnar rendering of decoded fields.
    Table,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineDisplayMode {
    Wrapped,
    NoWrap,
}

/// Which rows the Table view shows (R-4).
///
/// The table used to enumerate the whole file unconditionally, so switching
/// to it after a search or a DSL query threw the result away.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TableSource {
    #[default]
    AllLines,
    SearchResults,
    DslRows,
}

impl TableSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::AllLines => "All lines",
            Self::SearchResults => "Search results",
            Self::DslRows => "DSL results",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BadgeDensity {
    #[default]
    AlwaysVisible,
    FocusedLineEmphasis,
    Minimal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BadgePalette {
    #[default]
    Adaptive,
    Warm,
    Cool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ViewSettings {
    pub show_non_printable: bool,
    pub badge_density: BadgeDensity,
    pub badge_palette: BadgePalette,
}

/// Which colour scheme the window uses (R-8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ThemeMode {
    /// Follow the desktop's light / dark setting.
    #[default]
    System,
    Dark,
    Light,
}

impl ThemeMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Dark => "Dark",
            Self::Light => "Light",
        }
    }

    pub fn all() -> &'static [ThemeMode] {
        &[Self::System, Self::Dark, Self::Light]
    }
}

/// Font size, theme and wrap width (R-8). Separate from [`ViewSettings`]
/// because these describe the WINDOW rather than how a log line is
/// visualized — they are applied to the egui context, not to a line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AppearanceSettings {
    pub font_size: f32,
    pub theme: ThemeMode,
    /// Wrap width in monospace columns for Wrapped display mode. `0` means
    /// "wrap at the panel edge", the behaviour before this setting existed.
    pub wrap_columns: u32,
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            font_size: rust_log_view::infra::settings::DEFAULT_FONT_SIZE,
            theme: ThemeMode::default(),
            wrap_columns: 0,
        }
    }
}

// Workspace-level UI state and Action interpretation live in
// `ui::workspace_controller`. They are re-exported here so other modules
// can keep referencing `crate::app::Action` / `crate::app::ViewMode` etc.
// without knowing the controller exists.
