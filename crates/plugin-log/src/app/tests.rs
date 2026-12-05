use super::*;
use rust_log_view::infra::settings::HighlightPatternDto;
use std::collections::BTreeSet;

fn marks(values: &[u64]) -> BTreeSet<u64> {
    values.iter().copied().collect()
}

#[test]
fn next_bookmark_walks_forward_then_wraps() {
    let set = marks(&[3, 10, 42]);
    assert_eq!(next_bookmark_in(&set, None), Some(3));
    assert_eq!(next_bookmark_in(&set, Some(3)), Some(10));
    assert_eq!(next_bookmark_in(&set, Some(11)), Some(42));
    // Past the last mark → back to the first, not "no more bookmarks".
    assert_eq!(next_bookmark_in(&set, Some(42)), Some(3));
    assert_eq!(next_bookmark_in(&set, Some(9999)), Some(3));
}

#[test]
fn prev_bookmark_walks_backward_then_wraps() {
    let set = marks(&[3, 10, 42]);
    assert_eq!(prev_bookmark_in(&set, None), Some(42));
    assert_eq!(prev_bookmark_in(&set, Some(42)), Some(10));
    assert_eq!(prev_bookmark_in(&set, Some(4)), Some(3));
    assert_eq!(prev_bookmark_in(&set, Some(3)), Some(42));
}

#[test]
fn bookmark_navigation_on_an_empty_set_goes_nowhere() {
    let set = BTreeSet::new();
    assert_eq!(next_bookmark_in(&set, Some(5)), None);
    assert_eq!(prev_bookmark_in(&set, Some(5)), None);
}

#[test]
fn compiled_highlights_skip_disabled_empty_and_broken_patterns() {
    let mut state = AppState::new();
    state.highlight_patterns = vec![
        HighlightPatternDto {
            pattern: "ERROR".into(),
            color: 1,
            ..HighlightPatternDto::default()
        },
        HighlightPatternDto {
            pattern: "WARN".into(),
            enabled: false,
            ..HighlightPatternDto::default()
        },
        HighlightPatternDto {
            pattern: "   ".into(),
            ..HighlightPatternDto::default()
        },
        HighlightPatternDto {
            pattern: "(unclosed".into(),
            regex: true,
            ..HighlightPatternDto::default()
        },
    ];
    let compiled = state.compiled_highlights();
    assert_eq!(compiled.len(), 1, "only the one usable pattern survives");
    assert_eq!(compiled[0].0, 1);
    assert!(compiled[0].1.matches("an ERROR line"));
}

#[test]
fn editing_highlight_patterns_bumps_the_render_signature() {
    // Without this the cached tokens would keep the old colours.
    let mut state = AppState::new();
    let before = state.highlight_signature();
    state.touch_highlight_patterns();
    assert_ne!(state.highlight_signature(), before);
}

#[test]
fn a_project_document_without_a_source_reports_the_problem() {
    // R-8: an envelope naming no readable log restores the highlights
    // and says so, rather than silently doing nothing.
    use rust_log_view::infra::project_file::ProjectDocument;
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("orphan.rlvp");
    ProjectDocument {
        highlight_patterns: vec![HighlightPatternDto {
            pattern: "ERROR".into(),
            ..HighlightPatternDto::default()
        }],
        ..ProjectDocument::default()
    }
    .save(&path)
    .unwrap();

    let mut state = AppState::new();
    let doc = state.open_project(path, rust_log_view::types::FileEncoding::Utf8);
    assert!(doc.is_some(), "the document loaded even without a source");
    assert_eq!(state.highlight_patterns.len(), 1);
    let notice = state.ui_notice.expect("the user must be told");
    assert_eq!(notice.level, UiNoticeLevel::Error);
    assert!(notice.message.contains("no readable source log"));
}
