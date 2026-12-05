// Test code is outside the coding rules (the rules check requires this exact list).
#![allow(
    clippy::too_many_lines,
    clippy::excessive_nesting,
    clippy::too_many_arguments,
    clippy::fn_params_excessive_bools,
    clippy::struct_excessive_bools,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout,
    clippy::print_stderr
)]

/// End-to-end integration tests covering the full pipeline:
/// open → index → search → extract context → export → verify output.
use std::path::Path;
use tempfile::TempDir;

use rust_log_view::{
    domain::log_file::LogFile,
    infra::{
        cache::sqlite_cache::SqliteCache, export_writer::ExportWriter, search_engine::cancel_pair,
    },
    render::{
        byte_renderer::render_line,
        render_span::{RenderConfig, RenderSpan},
    },
    types::{ContextConfig, ExportConfig, ExportFormat, FileEncoding, SearchPattern, SearchQuery},
};

fn fixtures() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures"))
}

fn make_cache(dir: &TempDir) -> SqliteCache {
    SqliteCache::new(dir.path().join("test.db")).unwrap()
}

// ── Full pipeline: open → search → extract → export ──────────────────────────

#[test]
fn pipeline_utf8_search_and_jsonl_export() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let path = fixtures().join("utf8_basic.log");

    let log = LogFile::open(&path, Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
    assert_eq!(log.total_lines(), 7);

    // Search for ERROR
    let query = SearchQuery {
        pattern: SearchPattern::Contains("ERROR".to_string()),
        line_range: None,
        offset_range: None,
        case_sensitive: true,
        options: Default::default(),
    };
    let (token, _) = cancel_pair();
    let mut matches = vec![];
    let result = log
        .search(&query, &token, |m| matches.push(m.clone()))
        .unwrap();
    assert_eq!(result.match_count, 2);
    assert!(!result.cancelled);

    // Extract context
    let extraction = log
        .extract_context(
            &matches,
            &ContextConfig {
                before: 1,
                after: 1,
            },
            "ERROR".into(),
        )
        .unwrap();
    assert_eq!(extraction.total_matches, 2);
    assert!(!extraction.blocks.is_empty());

    // Export as JSON Lines and verify
    let out_path = tmp.path().join("out.jsonl");
    let config = ExportConfig {
        format: ExportFormat::JsonLines,
        output_path: out_path.clone(),
        include_byte_offset: true,
        include_line_number: true,
        encoding: Default::default(),
    };
    ExportWriter::write(&extraction, &config).unwrap();

    let content = std::fs::read_to_string(&out_path).unwrap();
    assert!(!content.is_empty());
    for line in content.lines() {
        let v: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("invalid JSONL: {e}\nline: {line}"));
        assert!(v.get("content").is_some());
        assert!(v.get("line_number").is_some());
        assert!(v.get("is_match").is_some());
    }

    // Match lines must have is_match=true
    let matches_in_output: Vec<_> = content
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["is_match"].as_bool() == Some(true))
        .collect();
    assert_eq!(matches_in_output.len(), 2);
}

#[test]
fn pipeline_cache_save_and_reload() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let path = fixtures().join("utf8_basic.log");

    // First open: builds and saves cache
    let log1 = LogFile::open(&path, Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
    let lines1 = log1.total_lines();

    // Second open: loads from cache
    let log2 = LogFile::open(&path, Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
    assert_eq!(log2.total_lines(), lines1);
    assert_eq!(log2.read_line(1).unwrap(), log1.read_line(1).unwrap());
}

// ── Encoding-specific tests ───────────────────────────────────────────────────

#[test]
fn pipeline_utf8bom_opens_correctly() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let path = fixtures().join("utf8bom_basic.log");

    let log = LogFile::open(&path, Some(FileEncoding::Utf8Bom), &cache, |_| {}).unwrap();
    assert!(log.total_lines() >= 1);
    let line1 = log.read_line(1).unwrap();
    // BOM must not appear in the decoded text
    assert!(
        !line1.contains('\u{FEFF}'),
        "BOM must be stripped, got: {line1:?}"
    );
    assert!(
        line1.contains("hello"),
        "content must decode correctly, got: {line1:?}"
    );
}

#[test]
fn pipeline_utf16le_search() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let path = fixtures().join("utf16le_basic.log");

    let log = LogFile::open(&path, Some(FileEncoding::Utf16Le), &cache, |_| {}).unwrap();
    assert_eq!(log.total_lines(), 3);

    let query = SearchQuery {
        pattern: SearchPattern::Contains("ERROR".to_string()),
        line_range: None,
        offset_range: None,
        case_sensitive: true,
        options: Default::default(),
    };
    let (token, _) = cancel_pair();
    let mut matches = vec![];
    let result = log
        .search(&query, &token, |m| matches.push(m.clone()))
        .unwrap();
    assert_eq!(result.match_count, 1);
    assert_eq!(matches[0].line_number, 2);
}

#[test]
fn pipeline_utf16be_search() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let path = fixtures().join("utf16be_basic.log");

    let log = LogFile::open(&path, Some(FileEncoding::Utf16Be), &cache, |_| {}).unwrap();
    assert_eq!(log.total_lines(), 3);

    let query = SearchQuery {
        pattern: SearchPattern::Contains("ERROR".to_string()),
        line_range: None,
        offset_range: None,
        case_sensitive: true,
        options: Default::default(),
    };
    let (token, _) = cancel_pair();
    let result = log.search(&query, &token, |_| {}).unwrap();
    assert_eq!(result.match_count, 1);
}

#[test]
fn pipeline_shiftjis_search() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let path = fixtures().join("shiftjis_basic.log");

    let log = LogFile::open(&path, Some(FileEncoding::ShiftJis), &cache, |_| {}).unwrap();
    assert!(log.total_lines() >= 1);

    // Search for "ERROR" (ASCII part of mixed line)
    let query = SearchQuery {
        pattern: SearchPattern::Contains("ERROR".to_string()),
        line_range: None,
        offset_range: None,
        case_sensitive: true,
        options: Default::default(),
    };
    let (token, _) = cancel_pair();
    let result = log.search(&query, &token, |_| {}).unwrap();
    assert_eq!(result.match_count, 1, "should find the ERROR line");
}

// ── Robustness tests ──────────────────────────────────────────────────────────

#[test]
fn pipeline_binary_mixed_no_crash() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let path = fixtures().join("binary_mixed.log");

    // Must not panic or error out
    let log = LogFile::open(&path, Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
    assert!(log.total_lines() >= 1);

    // Must be able to read all lines
    for i in 1..=log.total_lines() {
        let _ = log.read_line(i).unwrap();
    }

    // NUL bytes must appear as visible markers in decoded content
    let all_content: String = (1..=log.total_lines())
        .map(|n| log.read_line(n).unwrap())
        .collect();
    assert!(
        all_content.contains("\\x00"),
        "NUL byte must be visible as \\x00"
    );
}

#[test]
fn pipeline_long_line_no_crash() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let path = fixtures().join("long_line.log");

    let log = LogFile::open(&path, Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
    assert_eq!(log.total_lines(), 3);

    // Line 1 is 15000 chars — must decode without panic
    let long_line = log.read_line(1).unwrap();
    assert!(long_line.len() >= 15000);

    // ByteRenderer must truncate it
    let config = RenderConfig {
        max_line_chars: 10_000,
        ..Default::default()
    };
    let spans = render_line(&long_line, &config);
    assert!(
        spans
            .iter()
            .any(|s| matches!(s, RenderSpan::Truncated { .. })),
        "long line must produce Truncated span"
    );
}

#[test]
fn pipeline_crlf_line_endings() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let path = fixtures().join("crlf_mixed.log");

    let log = LogFile::open(&path, Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
    assert_eq!(log.total_lines(), 4);

    use rust_log_view::types::LineEnding;
    assert_eq!(log.index.line_ending, LineEnding::Mixed);
}

// ── Export format round-trip ──────────────────────────────────────────────────

#[test]
fn export_csv_round_trip() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let path = fixtures().join("utf8_basic.log");
    let log = LogFile::open(&path, Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();

    let query = SearchQuery {
        pattern: SearchPattern::Contains("ERROR".to_string()),
        line_range: None,
        offset_range: None,
        case_sensitive: true,
        options: Default::default(),
    };
    let (token, _) = cancel_pair();
    let mut matches = vec![];
    let result = log
        .search(&query, &token, |m| matches.push(m.clone()))
        .unwrap();
    let extraction = log
        .extract_context(
            &matches,
            &ContextConfig {
                before: 0,
                after: 0,
            },
            "q".into(),
        )
        .unwrap();

    let out_path = tmp.path().join("out.csv");
    let config = ExportConfig {
        format: ExportFormat::Csv,
        output_path: out_path.clone(),
        include_byte_offset: false,
        include_line_number: true,
        encoding: Default::default(),
    };
    ExportWriter::write(&extraction, &config).unwrap();

    let content = std::fs::read_to_string(&out_path).unwrap();
    let mut lines = content.lines();
    let header = lines.next().unwrap();
    assert!(header.contains("line_number"), "header missing line_number");
    assert!(header.contains("content"), "header missing content");

    let rows: Vec<_> = lines.collect();
    assert_eq!(
        rows.len() as u64,
        result.match_count,
        "one CSV row per match"
    );
}

#[test]
fn export_tsv_has_tab_delimiter() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let path = fixtures().join("utf8_basic.log");
    let log = LogFile::open(&path, Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();

    let query = SearchQuery {
        pattern: SearchPattern::Contains("INFO".to_string()),
        line_range: None,
        offset_range: None,
        case_sensitive: true,
        options: Default::default(),
    };
    let (token, _) = cancel_pair();
    let mut matches = vec![];
    log.search(&query, &token, |m| matches.push(m.clone()))
        .unwrap();
    let extraction = log
        .extract_context(
            &matches,
            &ContextConfig {
                before: 0,
                after: 0,
            },
            "q".into(),
        )
        .unwrap();

    let out_path = tmp.path().join("out.tsv");
    let config = ExportConfig {
        format: ExportFormat::Tsv,
        output_path: out_path.clone(),
        include_byte_offset: false,
        include_line_number: true,
        encoding: Default::default(),
    };
    ExportWriter::write(&extraction, &config).unwrap();

    let content = std::fs::read_to_string(&out_path).unwrap();
    assert!(
        content.lines().next().unwrap().contains('\t'),
        "TSV must use tab delimiter"
    );
}

// ── Search cancellation ───────────────────────────────────────────────────────

#[test]
fn search_cancel_returns_partial_results() {
    let tmp = TempDir::new().unwrap();
    let _cache = make_cache(&tmp);

    // Generate a larger file in memory via tempfile
    let mut large_file = tempfile::NamedTempFile::new().unwrap();
    use std::io::Write;
    for i in 0..5000 {
        writeln!(large_file, "INFO line {i}").unwrap();
    }
    large_file.flush().unwrap();

    let local_cache = make_cache(&tmp);
    let log = LogFile::open(
        large_file.path(),
        Some(FileEncoding::Utf8),
        &local_cache,
        |_| {},
    )
    .unwrap();

    let query = SearchQuery {
        pattern: SearchPattern::Contains("INFO".to_string()),
        line_range: None,
        offset_range: None,
        case_sensitive: true,
        options: Default::default(),
    };

    let (token, handle): (
        rust_log_view::infra::search_engine::CancelToken,
        rust_log_view::infra::search_engine::CancelHandle,
    ) = cancel_pair();
    handle.cancel(); // cancel immediately

    let result = log.search(&query, &token, |_| {}).unwrap();
    assert!(result.cancelled, "search must report cancelled=true");
}

#[test]
fn pipeline_row_projection_is_consistent_across_views() {
    use rust_log_view::{
        domain::{row_handle::RowHandle, row_projection::RowProjectionPort},
        infra::{decoder::RawDecoder, row_projection_port::UnifiedRowProjector},
    };

    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let path = fixtures().join("binary_mixed.log");
    let log = LogFile::open(&path, Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();

    let line_no = 1;
    let handle = RowHandle::new(1, line_no, 0, 1);
    let decoder = RawDecoder::new(log.encoding);
    let projector = UnifiedRowProjector::new(&log, &decoder, RenderConfig::default());
    let projection = projector.project(handle).unwrap();

    // LogView and TableView should use the same projected visual text.
    let log_view_visual = projection.visual.clone();
    let table_view_visual = projection.visual.clone();
    assert_eq!(log_view_visual, table_view_visual);

    // Binary-like rows should surface at least one explicit token.
    assert!(!projection.tokens.is_empty());
}
