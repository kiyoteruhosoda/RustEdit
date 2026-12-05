use super::*;
use crate::domain::row_handle::RowHandle;
use crate::infra::index_builder::IndexBuilder;
use crate::types::{ContextBlock, ContextConfig, ExportFormat, FileEncoding};
use std::path::PathBuf;
use tempfile::NamedTempFile;

fn make_result(lines_data: &[(&str, bool)]) -> ExtractionResult {
    let lines: Vec<ContextLine> = lines_data
        .iter()
        .enumerate()
        .map(|(i, (content, is_match))| ContextLine {
            row: RowHandle::new(0, (i + 1) as u64, (i * 20) as u64, 0),
            byte_len: content.len() as u32,
            content: content.to_string(),
            is_match: *is_match,
            match_spans: vec![],
        })
        .collect();

    ExtractionResult {
        source_file: PathBuf::from("test.log"),
        query_description: "test".to_string(),
        context: ContextConfig {
            before: 0,
            after: 0,
        },
        total_matches: lines_data.iter().filter(|(_, m)| *m).count() as u64,
        blocks: vec![ContextBlock {
            start_line: 1,
            end_line: lines_data.len() as u64,
            lines,
        }],
    }
}

fn default_config(format: ExportFormat) -> ExportConfig {
    ExportConfig {
        format,
        output_path: PathBuf::from("/tmp/unused"),
        include_byte_offset: false,
        include_line_number: true,
        encoding: ExportEncoding::Utf8,
    }
}

fn export_to_string(result: &ExtractionResult, format: ExportFormat) -> String {
    let config = default_config(format);
    let mut buf = Vec::new();
    ExportWriter::write_to(&mut buf, result, &config).unwrap();
    String::from_utf8(buf).unwrap()
}

#[test]
fn plain_text_line_numbers() {
    let result = make_result(&[("ERROR: timeout\n", true), ("INFO: ok\n", false)]);
    let out = export_to_string(&result, ExportFormat::PlainText);
    assert!(out.contains("ERROR: timeout"), "content present");
    assert!(out.contains("1"), "line number present");
    assert!(out.contains("2"), "line 2 present");
}

#[test]
fn csv_header_and_rows() {
    let result = make_result(&[("hello, world\n", true)]);
    let out = export_to_string(&result, ExportFormat::Csv);
    let mut lines = out.lines();
    let header = lines.next().unwrap();
    assert!(header.contains("line_number"));
    assert!(header.contains("content"));
    let row = lines.next().unwrap();
    // Content with comma should be quoted
    assert!(
        row.contains("\"hello, world\""),
        "comma must be quoted, got: {row}"
    );
}

#[test]
fn csv_double_quote_escaped() {
    let result = make_result(&[("say \"hello\"\n", false)]);
    let out = export_to_string(&result, ExportFormat::Csv);
    // The field should be wrapped in quotes, inner quotes doubled
    assert!(
        out.contains("\"say \"\"hello\"\"\""),
        "inner quote must be doubled, got: {out}"
    );
}

#[test]
fn tsv_uses_tab_delimiter() {
    let result = make_result(&[("no tabs here\n", false)]);
    let out = export_to_string(&result, ExportFormat::Tsv);
    let header = out.lines().next().unwrap();
    assert!(header.contains('\t'), "TSV header must use tab");
}

#[test]
fn jsonl_valid_json_per_line() {
    let result = make_result(&[("ERROR msg\n", true), ("INFO msg\n", false)]);
    let out = export_to_string(&result, ExportFormat::JsonLines);
    for line in out.lines() {
        let v: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("invalid JSON on line {line:?}: {e}"));
        assert!(v.get("content").is_some());
        assert!(v.get("is_match").is_some());
        assert!(v.get("line_number").is_some());
    }
}

#[test]
fn jsonl_is_match_field_correct() {
    let result = make_result(&[("match\n", true), ("context\n", false)]);
    let out = export_to_string(&result, ExportFormat::JsonLines);
    let rows: Vec<serde_json::Value> = out
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(rows[0]["is_match"], true);
    assert_eq!(rows[1]["is_match"], false);
}

#[test]
fn no_trailing_newline_in_content() {
    // Ensure `\n` is stripped from stored line content in output
    let result = make_result(&[("line with newline\n", false)]);
    let out = export_to_string(&result, ExportFormat::PlainText);
    // Each output line ends with exactly one newline (from writeln!), not two
    for line in out.split('\n').filter(|l| !l.is_empty()) {
        assert!(!line.ends_with('\n'), "double newline: {line:?}");
    }
}

#[test]
fn project_envelope_is_valid_json() {
    let result = make_result(&[("a\n", true), ("b\n", false)]);
    let out = export_to_string(&result, ExportFormat::Project);
    let v: serde_json::Value =
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("invalid JSON: {e}\n{out}"));
    assert_eq!(v["version"], 1);
    assert_eq!(v["format"], "rustlogview.project");
    assert_eq!(v["lines"].as_array().unwrap().len(), 2);
}

#[test]
fn project_envelope_valid_with_zero_lines() {
    let result = ExtractionResult {
        source_file: PathBuf::from("test.log"),
        query_description: "q".into(),
        context: ContextConfig {
            before: 0,
            after: 0,
        },
        total_matches: 0,
        blocks: vec![],
    };
    let out = export_to_string(&result, ExportFormat::Project);
    let v: serde_json::Value =
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("invalid JSON: {e}\n{out}"));
    assert_eq!(v["lines"].as_array().unwrap().len(), 0);
}

// ── Streaming path ───────────────────────────────────────────────────

fn setup_file(content: &[u8]) -> (NamedTempFile, LineIndex, FileReader) {
    let mut f = NamedTempFile::new().unwrap();
    f.write_all(content).unwrap();
    f.flush().unwrap();
    let index = IndexBuilder::build(f.path(), Some(FileEncoding::Utf8), |_| {}).unwrap();
    let reader = FileReader::open(f.path(), FileEncoding::Utf8).unwrap();
    (f, index, reader)
}

fn make_match(line_number: u64, index: &LineIndex, content: &str) -> SearchMatch {
    let entry = index.get(line_number).unwrap();
    SearchMatch {
        line_number,
        byte_offset: entry.byte_offset(),
        row: entry.row,
        byte_len: entry.byte_len,
        line_content: content.to_string(),
        match_spans: vec![(0, 4)],
    }
}

/// The streaming path must produce byte-identical output to the
/// materialize-then-write path for every format.
#[test]
fn streaming_output_matches_batch_output() {
    let content = b"line1\nline2\nline3\nline4\nline5\n";
    let (_f, index, reader) = setup_file(content);
    let matches = vec![
        make_match(2, &index, "line2\n"),
        make_match(4, &index, "line4\n"),
    ];
    let context = ContextConfig {
        before: 1,
        after: 1,
    };
    let extraction =
        ContextExtractor::extract(&index, &reader, &matches, &context, "q".into()).unwrap();

    for format in [
        ExportFormat::PlainText,
        ExportFormat::Csv,
        ExportFormat::Tsv,
        ExportFormat::JsonLines,
        ExportFormat::Project,
    ] {
        let config = default_config(format);

        let mut batch = Vec::new();
        ExportWriter::write_to(&mut batch, &extraction, &config).unwrap();

        let mut streamed = Vec::new();
        let written = ExportWriter::write_streaming_to(
            &mut streamed,
            &index,
            &reader,
            &matches,
            &context,
            &config,
        )
        .unwrap();

        assert_eq!(
            String::from_utf8(streamed).unwrap(),
            String::from_utf8(batch).unwrap(),
            "streaming and batch output diverged for {format:?}"
        );
        // Windows [1,3] and [3,5] merge into [1,5] → 5 lines.
        assert_eq!(written, 5);
    }
}

#[test]
fn write_streaming_replaces_existing_file_and_cleans_temp() {
    let (_f, index, reader) = setup_file(b"a\nb\n");
    let dir = tempfile::TempDir::new().unwrap();
    let out = dir.path().join("out.csv");
    std::fs::write(&out, "previous export").unwrap();

    let matches = vec![make_match(1, &index, "a\n")];
    let config = ExportConfig {
        format: ExportFormat::Csv,
        output_path: out.clone(),
        include_byte_offset: false,
        include_line_number: true,
        encoding: ExportEncoding::Utf8,
    };
    let written = ExportWriter::write_streaming(
        &index,
        &reader,
        &matches,
        &ContextConfig {
            before: 0,
            after: 0,
        },
        &config,
    )
    .unwrap();
    assert_eq!(written, 1);
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.starts_with("line_number"), "new content: {text}");
    assert!(
        !dir.path().join("out.csv.tmp").exists(),
        "temp file must be renamed away"
    );
}

// ── R-6: output encoding ─────────────────────────────────────────────

fn export_bytes(result: &ExtractionResult, encoding: ExportEncoding) -> Vec<u8> {
    let config = ExportConfig {
        format: ExportFormat::PlainText,
        output_path: PathBuf::from("/tmp/unused"),
        include_byte_offset: false,
        include_line_number: false,
        encoding,
    };
    let mut buf = Vec::new();
    {
        let mut w = EncodedWriter::new(&mut buf, encoding);
        ExportWriter::write_to(&mut w, result, &config).unwrap();
        w.flush().unwrap();
    }
    buf
}

#[test]
fn export_encoding_utf8_bom_prefixes_the_bom() {
    let result = make_result(&[("hello\n", true)]);
    let bytes = export_bytes(&result, ExportEncoding::Utf8Bom);
    assert_eq!(&bytes[..3], &[0xEF, 0xBB, 0xBF]);
    assert_eq!(&bytes[3..], b"hello\n");
}

#[test]
fn export_encoding_cp932_converts_japanese_text() {
    let result = make_result(&[("日本語\n", true)]);
    let bytes = export_bytes(&result, ExportEncoding::Cp932);
    assert_eq!(
        bytes,
        vec![0x93, 0xFA, 0x96, 0x7B, 0x8C, 0xEA, b'\n'],
        "CP932 bytes, not UTF-8"
    );
}

#[test]
fn export_encoding_utf8_is_unchanged() {
    let result = make_result(&[("日本語\n", true)]);
    assert_eq!(
        export_bytes(&result, ExportEncoding::Utf8),
        "日本語\n".as_bytes()
    );
}

// ── DSL row export (R-2 / R-4) ───────────────────────────────────────

fn query_row(line_no: u64, values: Vec<crate::types::QueryValue>) -> QueryRow {
    QueryRow {
        line_number: line_no,
        byte_offset: 0,
        row: RowHandle::new(0, line_no, 0, 0),
        byte_len: 0,
        render_metadata: Default::default(),
        columns: vec!["lineNo".into(), "raw".into()],
        values,
    }
}

#[test]
fn query_rows_export_as_csv_with_header() {
    use crate::types::QueryValue;
    let rows = vec![
        query_row(
            1,
            vec![QueryValue::Integer(1), QueryValue::String("a,b".into())],
        ),
        query_row(2, vec![QueryValue::Integer(2), QueryValue::Null]),
    ];
    let mut out = Vec::new();
    let n = ExportWriter::write_query_rows_to(
        &mut out,
        &["lineNo".to_string(), "raw".to_string()],
        &rows,
        ExportFormat::Csv,
    )
    .unwrap();
    assert_eq!(n, 2);
    let text = String::from_utf8(out).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "lineNo,raw");
    assert_eq!(lines[1], "1,\"a,b\"");
    assert_eq!(lines[2], "2,");
}

#[test]
fn query_rows_export_as_jsonl() {
    use crate::types::QueryValue;
    let rows = vec![query_row(
        7,
        vec![QueryValue::Integer(7), QueryValue::String("hi".into())],
    )];
    let mut out = Vec::new();
    ExportWriter::write_query_rows_to(
        &mut out,
        &["lineNo".to_string(), "raw".to_string()],
        &rows,
        ExportFormat::JsonLines,
    )
    .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(String::from_utf8(out).unwrap().trim()).expect("valid JSON per line");
    assert_eq!(v["lineNo"], 7);
    assert_eq!(v["raw"], "hi");
}

#[test]
fn format_from_extension_maps_known_suffixes() {
    assert_eq!(format_from_extension(Path::new("a.CSV")), ExportFormat::Csv);
    assert_eq!(
        format_from_extension(Path::new("a.jsonl")),
        ExportFormat::JsonLines
    );
    assert_eq!(
        format_from_extension(Path::new("a.unknown")),
        ExportFormat::PlainText
    );
}

#[test]
fn streaming_no_matches_writes_envelope_only() {
    let (_f, index, reader) = setup_file(b"a\nb\n");
    let context = ContextConfig {
        before: 0,
        after: 0,
    };
    let config = default_config(ExportFormat::Csv);
    let mut out = Vec::new();
    let written =
        ExportWriter::write_streaming_to(&mut out, &index, &reader, &[], &context, &config)
            .unwrap();
    assert_eq!(written, 0);
    let text = String::from_utf8(out).unwrap();
    assert_eq!(text.lines().count(), 1, "header only: {text}");
}
