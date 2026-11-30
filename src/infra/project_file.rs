//! `.rlvp` project files (R-8).
//!
//! A project file records an investigation: which log was open, what was
//! searched, which lines were bookmarked, which patterns were highlighted —
//! plus, for a project written by the *export* path, the extracted lines
//! themselves.
//!
//! Until now the format was write-only (the streaming `ProjectExporter` in
//! `export_writer`). This module is the counterpart that reads one back, and
//! the writer for the richer "save my session" document. Both spellings load:
//! every field is optional, so a v1 envelope produced by the exporter (which
//! carries only `lines`) restores what it has and defaults the rest.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::LogViewError;
use crate::infra::settings::{HighlightPatternDto, SearchHistoryEntry};

/// Current document version. Readers accept anything they can parse; the
/// version exists so a future breaking change can be detected rather than
/// silently mis-read.
pub const PROJECT_VERSION: u32 = 1;
pub const PROJECT_FORMAT: &str = "rustlogview.project";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectDocument {
    pub version: u32,
    pub format: String,
    /// The log this project describes. Absent in envelopes written before
    /// the field existed — such a file can still be inspected, but cannot
    /// reopen its source.
    pub source_file: Option<PathBuf>,
    /// What produced the saved rows ("contains: ERROR", a DSL query, …).
    pub query_description: Option<String>,
    /// Bookmarked line numbers, ascending.
    pub bookmarks: Vec<u64>,
    pub highlight_patterns: Vec<HighlightPatternDto>,
    pub search_history: Vec<SearchHistoryEntry>,
    /// Extracted lines, when the project was written by the export path.
    pub lines: Vec<ProjectLine>,
}

impl Default for ProjectDocument {
    fn default() -> Self {
        Self {
            version: PROJECT_VERSION,
            format: PROJECT_FORMAT.to_string(),
            source_file: None,
            query_description: None,
            bookmarks: Vec::new(),
            highlight_patterns: Vec::new(),
            search_history: Vec::new(),
            lines: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectLine {
    pub line_number: u64,
    pub byte_offset: u64,
    pub byte_len: u32,
    pub content: String,
    pub is_match: bool,
    pub match_spans: Vec<(usize, usize)>,
}

impl ProjectDocument {
    pub fn load(path: &Path) -> Result<Self, LogViewError> {
        let bytes = std::fs::read(path)?;
        let doc: ProjectDocument = serde_json::from_slice(&bytes).map_err(|e| {
            LogViewError::Encoding(format!(
                "{}: not a readable project file: {e}",
                path.display()
            ))
        })?;
        if doc.format != PROJECT_FORMAT {
            return Err(LogViewError::Encoding(format!(
                "{}: unexpected project format '{}' (expected '{PROJECT_FORMAT}')",
                path.display(),
                doc.format
            )));
        }
        if doc.version > PROJECT_VERSION {
            return Err(LogViewError::Encoding(format!(
                "{}: project version {} is newer than this build understands ({PROJECT_VERSION})",
                path.display(),
                doc.version
            )));
        }
        Ok(doc)
    }

    /// Write the document atomically — a crash mid-write must not leave an
    /// unparsable project behind, the same guarantee the exporters give.
    pub fn save(&self, path: &Path) -> Result<(), LogViewError> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|e| LogViewError::Encoding(format!("project serialize error: {e}")))?;
        let tmp = path.with_extension("rlvp.tmp");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// The source log, if it is named AND still on disk.
    pub fn resolved_source(&self) -> Option<PathBuf> {
        self.source_file.clone().filter(|p| p.exists())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ProjectDocument {
        ProjectDocument {
            source_file: Some(PathBuf::from("/logs/app.log")),
            query_description: Some("contains: ERROR".into()),
            bookmarks: vec![3, 17, 42],
            highlight_patterns: vec![HighlightPatternDto {
                pattern: "ERROR".into(),
                regex: false,
                case_sensitive: true,
                color: 1,
                enabled: true,
            }],
            search_history: vec![SearchHistoryEntry {
                pattern: "ERROR".into(),
                ..Default::default()
            }],
            lines: vec![ProjectLine {
                line_number: 3,
                content: "ERROR boom".into(),
                is_match: true,
                match_spans: vec![(0, 5)],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn round_trips_through_disk() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("session.rlvp");
        let doc = sample();
        doc.save(&path).unwrap();
        assert_eq!(ProjectDocument::load(&path).unwrap(), doc);
    }

    #[test]
    fn an_export_envelope_without_the_session_fields_still_loads() {
        // What the streaming exporter wrote before this module existed.
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("export.rlvp");
        std::fs::write(
            &path,
            br#"{
  "version": 1,
  "format": "rustlogview.project",
  "include_line_number": true,
  "include_byte_offset": false,
  "lines": [
    {"line_number": 7, "byte_offset": 100, "byte_len": 12, "content": "ERROR boom", "is_match": true, "match_spans": [[0,5]]}
  ]
}"#,
        )
        .unwrap();
        let doc = ProjectDocument::load(&path).unwrap();
        assert_eq!(doc.lines.len(), 1);
        assert_eq!(doc.lines[0].line_number, 7);
        assert!(doc.bookmarks.is_empty());
        assert!(doc.source_file.is_none());
    }

    #[test]
    fn a_foreign_json_document_is_rejected_by_name() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("other.rlvp");
        std::fs::write(&path, br#"{"format":"something.else"}"#).unwrap();
        let err = ProjectDocument::load(&path).expect_err("format must be checked");
        assert!(err.to_string().contains("something.else"), "{err}");
    }

    #[test]
    fn a_future_version_is_refused_rather_than_half_read() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("future.rlvp");
        std::fs::write(&path, br#"{"format":"rustlogview.project","version":99}"#).unwrap();
        assert!(ProjectDocument::load(&path).is_err());
    }

    #[test]
    fn a_missing_source_file_is_reported_as_unresolved() {
        let doc = ProjectDocument {
            source_file: Some(PathBuf::from("/definitely/not/here.log")),
            ..Default::default()
        };
        assert!(doc.resolved_source().is_none());
    }
}
