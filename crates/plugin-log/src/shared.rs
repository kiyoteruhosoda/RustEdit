//! What every log tab has in common: display preferences, standing highlights
//! and the search history. Tabs copy these in before they draw, so changing a
//! setting reaches all of them.

use std::cell::RefCell;
use std::rc::Rc;

use rust_log_view::infra::settings::{AppSettings, HighlightPatternDto, SearchHistoryEntry};
use rust_log_view::types::{ExportEncoding, ExportFormat, FileEncoding};

use crate::app::AppState;
use crate::ui::settings_binding;

pub type SharedLog = Rc<RefCell<LogPrefs>>;

pub struct LogPrefs {
    /// An `AppState` with no files: the existing conversions to and from the
    /// settings file already speak it, and it holds exactly these fields.
    pub view: AppState,
    pub default_encoding: FileEncoding,
    pub export_format: ExportFormat,
    pub export_encoding: ExportEncoding,
    pub search_history: Vec<SearchHistoryEntry>,
    pub highlight_patterns: Vec<HighlightPatternDto>,
    /// Bumped when `highlight_patterns` changes, so tabs know to pick it up.
    pub highlight_revision: u64,
    /// The file as read, so fields nothing here owns survive a write.
    document: AppSettings,
}

impl LogPrefs {
    pub fn load() -> SharedLog {
        Rc::new(RefCell::new(Self::from_document(
            settings_binding::repository().load(),
        )))
    }

    pub fn from_document(document: AppSettings) -> Self {
        let mut view = AppState::new();
        settings_binding::apply_view_settings(&mut view, &document.view);
        Self {
            view,
            default_encoding: document.default_encoding.unwrap_or(FileEncoding::Utf8),
            export_format: settings_binding::export_format_from(&document.export.format),
            export_encoding: settings_binding::export_encoding_from(&document.export.encoding),
            search_history: document.search_history.clone(),
            highlight_patterns: document.highlight_patterns.clone(),
            highlight_revision: 0,
            document,
        }
    }

    pub fn to_document(&self) -> AppSettings {
        let mut document = self.document.clone();
        document.view = settings_binding::collect_view_settings(&self.view);
        document.default_encoding = Some(self.default_encoding);
        document.export.format = settings_binding::export_format_to(self.export_format).into();
        document.export.encoding =
            settings_binding::export_encoding_to(self.export_encoding).into();
        document.search_history = self.search_history.clone();
        document.highlight_patterns = self.highlight_patterns.clone();
        document
    }

    pub fn save(&self) -> Result<(), String> {
        settings_binding::repository()
            .save(&self.to_document())
            .map_err(|e| e.to_string())
    }
}
