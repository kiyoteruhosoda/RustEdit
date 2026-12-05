use super::*;
use crate::{
    domain::schema::{FieldType, LogSchema, SchemaField},
    infra::{
        decoder::{DelimitedDecoder, JsonlDecoder, RawDecoder, RowDecoder},
        index_builder::IndexBuilder,
        reader::FileReader,
        search_engine::cancel_pair,
    },
    types::FileEncoding,
};
use std::collections::BTreeMap;
use std::io::Write;
use tempfile::NamedTempFile;

fn write_file(content: &[u8]) -> NamedTempFile {
    let mut f = NamedTempFile::new().unwrap();
    f.write_all(content).unwrap();
    f.flush().unwrap();
    f
}

fn setup(content: &[u8]) -> (NamedTempFile, LineIndex, FileReader) {
    let f = write_file(content);
    let idx = IndexBuilder::build(f.path(), Some(FileEncoding::Utf8), |_| {}).unwrap();
    let reader = FileReader::open(f.path(), FileEncoding::Utf8).unwrap();
    (f, idx, reader)
}

fn run_dsl(content: &[u8], decoder: Box<dyn RowDecoder>, src: &str) -> QueryResult {
    let (_f, idx, reader) = setup(content);
    let (token, _) = cancel_pair();
    let mut emitted: Vec<u64> = Vec::new();
    let mut cb = |row: &QueryRow| {
        emitted.push(row.line_number());
    };
    execute_dsl(src, &idx, &reader, decoder.as_ref(), &token, &mut cb).unwrap()
}

#[test]
fn jsonl_query_survives_blank_and_malformed_lines() {
    // N-5 regression: one blank / non-JSON line aborted the whole query
    // with "JSON Lines parse error" and zero results.
    let r = run_dsl(
        b"{\"a\":1}\n\n{\"a\":2}\nstack trace line\n",
        Box::new(JsonlDecoder::new(FileEncoding::Utf8, None)),
        "where raw.contains(\"a\")",
    );
    assert_eq!(r.scanned, 4);
    // Lines 1, 3 and 4 contain "a"; the blank line simply doesn't match.
    assert_eq!(r.rows.len(), 3);
}

#[test]
fn where_raw_contains() {
    let r = run_dsl(
        b"INFO ok\nERROR boom\nWARN slow\nERROR retry\n",
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        "where raw.contains(\"ERROR\")",
    );
    assert_eq!(r.rows.len(), 2);
    assert_eq!(r.rows[0].line_number(), 2);
    assert_eq!(r.rows[1].line_number(), 4);
}

#[test]
fn where_raw_has_non_printable_detects_visible_nul_marker() {
    let r = run_dsl(
        b"INFO ok\nbad\x00line\nWARN\n",
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        "where raw.hasNonPrintable()",
    );
    assert_eq!(r.rows.len(), 1);
    assert_eq!(r.rows[0].line_number(), 2);
}

#[test]
fn where_raw_regex_with_context() {
    let r = run_dsl(
        b"a\nb\nERROR1\nc\nd\nWARN1\ne\nf\n",
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        "where raw.regex(\"ERROR|WARN\") | context before 1 after 1",
    );
    // Match lines: 3, 6 → windows [2,4] + [5,7] merge into [2,7]
    let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
    assert_eq!(lines, vec![2, 3, 4, 5, 6, 7]);
}

#[test]
fn where_lineno_range() {
    let r = run_dsl(
        b"a\nb\nc\nd\ne\nf\ng\n",
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        "where lineNo >= 3 && lineNo <= 5",
    );
    let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
    assert_eq!(lines, vec![3, 4, 5]);
}

#[test]
fn select_explicit_columns() {
    let r = run_dsl(
        b"hello\nworld\n",
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        "where lineNo >= 1 | select lineNo, raw",
    );
    assert_eq!(r.columns, vec!["lineNo", "raw"]);
    assert_eq!(r.rows[0].values[0], QueryValue::Integer(1));
    match &r.rows[0].values[1] {
        QueryValue::String(s) => assert_eq!(s, "hello"),
        other => panic!("expected string raw, got {other:?}"),
    }
}

#[test]
fn limit_clauses() {
    let r = run_dsl(
        b"a\nb\nc\nd\ne\n",
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        "where lineNo >= 1 | limit 2",
    );
    assert_eq!(r.rows.len(), 2);
}

#[test]
fn unknown_field_in_select_errors() {
    let (_f, idx, reader) = setup(b"x\n");
    let (token, _) = cancel_pair();
    let res = execute_dsl(
        "where lineNo >= 1 | select bogus",
        &idx,
        &reader,
        &RawDecoder::new(FileEncoding::Utf8),
        &token,
        &mut |_| {},
    );
    assert!(res.is_err());
}

fn level_msg_schema() -> LogSchema {
    LogSchema {
        name: "test".into(),
        format: "csv".into(),
        encoding: None,
        delimiter: Some(','),
        columns: vec![
            SchemaField {
                name: "level".into(),
                field_type: FieldType::String,
            },
            SchemaField {
                name: "statusCode".into(),
                field_type: FieldType::Integer,
            },
            SchemaField {
                name: "message".into(),
                field_type: FieldType::String,
            },
        ],
        metadata: BTreeMap::new(),
    }
}

#[test]
fn typed_compare_with_schema() {
    let r = run_dsl(
        b"INFO,200,ok\nERROR,500,boom\nWARN,404,slow\nERROR,503,timeout\n",
        Box::new(DelimitedDecoder::new(
            FileEncoding::Utf8,
            ',',
            Some(level_msg_schema()),
        )),
        "where level == \"ERROR\" && statusCode >= 500",
    );
    let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
    assert_eq!(lines, vec![2, 4]);
}

#[test]
fn null_check_for_unparseable_typed_field() {
    // statusCode is Integer; "abc" → null
    let r = run_dsl(
        b"INFO,200,ok\nINFO,abc,bad\nINFO,404,not-found\n",
        Box::new(DelimitedDecoder::new(
            FileEncoding::Utf8,
            ',',
            Some(level_msg_schema()),
        )),
        "where statusCode == null",
    );
    assert_eq!(r.rows.len(), 1);
    assert_eq!(r.rows[0].line_number(), 2);
}

#[test]
fn jsonl_typed_decode_with_schema() {
    let schema = LogSchema {
        name: "j".into(),
        format: "jsonl".into(),
        encoding: None,
        delimiter: None,
        columns: vec![
            SchemaField {
                name: "level".into(),
                field_type: FieldType::String,
            },
            SchemaField {
                name: "statusCode".into(),
                field_type: FieldType::Integer,
            },
        ],
        metadata: BTreeMap::new(),
    };
    let r = run_dsl(
        b"{\"level\":\"INFO\",\"statusCode\":200}\n{\"level\":\"ERROR\",\"statusCode\":500}\n",
        Box::new(JsonlDecoder::new(FileEncoding::Utf8, Some(schema))),
        "where level == \"ERROR\"",
    );
    assert_eq!(r.rows.len(), 1);
    assert_eq!(r.rows[0].line_number(), 2);
}

#[test]
fn not_operator_excludes_lines() {
    let r = run_dsl(
        b"INFO ok\nDEBUG hi\nERROR boom\n",
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        "where !raw.contains(\"DEBUG\")",
    );
    assert_eq!(r.rows.len(), 2);
}

#[test]
fn limit_applies_to_match_lines_then_context_expands() {
    let r = run_dsl(
        b"x\nERROR\nx\nERROR\nx\nERROR\nx\n",
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        "where raw.contains(\"ERROR\") | limit 2 | context before 1 after 1",
    );
    // Limit caps to first 2 ERROR matches (lines 2 and 4)
    // Context windows [1,3] + [3,5] → merged [1,5]
    let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
    assert_eq!(lines, vec![1, 2, 3, 4, 5]);
}

#[test]
fn limit_zero_returns_no_rows() {
    let r = run_dsl(
        b"a\nb\nc\n",
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        "where lineNo >= 1 | limit 0",
    );
    assert_eq!(r.rows.len(), 0, "limit 0 must yield zero rows (N-9)");
}

#[test]
fn ne_matches_on_type_mismatch() {
    // level is a String column; comparing it to an integer can never be
    // equal, so `!=` must match every row (N-6: `!=` is the negation
    // of `==`, not "comparable and different").
    let r = run_dsl(
        b"INFO,200,ok\nERROR,500,boom\n",
        Box::new(DelimitedDecoder::new(
            FileEncoding::Utf8,
            ',',
            Some(level_msg_schema()),
        )),
        "where level != 5",
    );
    assert_eq!(r.rows.len(), 2);
}

#[test]
fn ne_still_filters_equal_values() {
    let r = run_dsl(
        b"INFO,200,ok\nERROR,500,boom\nINFO,404,miss\n",
        Box::new(DelimitedDecoder::new(
            FileEncoding::Utf8,
            ',',
            Some(level_msg_schema()),
        )),
        "where level != \"INFO\"",
    );
    let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
    assert_eq!(lines, vec![2]);
}

// ── LIKE translation (N-23: the only implementation left) ───────────

#[test]
fn like_to_regex_translates_wildcards() {
    assert_eq!(like_to_regex("foo%bar"), "^foo.*bar$");
    assert_eq!(like_to_regex("a_b"), "^a.b$");
}

#[test]
fn like_to_regex_escapes_regex_metachars() {
    assert_eq!(like_to_regex("a.b"), r"^a\.b$");
    assert_eq!(like_to_regex("(x)"), r"^\(x\)$");
}

#[test]
fn like_to_regex_honours_backslash_escapes() {
    // `\%` matches a literal percent, not "anything".
    let re = Regex::new(&like_to_regex(r"\%")).unwrap();
    assert!(re.is_match("%"));
    assert!(!re.is_match("anything"));
}

// ── N-20: string literal escapes ────────────────────────────────────

#[test]
fn contains_matches_a_quoted_substring() {
    // Before N-20 the escape reached `contains` as `\"hi\"`, so there
    // was no way to search for a quoted phrase at all.
    let r = run_dsl(
        b"say \"hi\" there\nplain line\n",
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        "where raw.contains(\"\\\"hi\\\"\")",
    );
    assert_eq!(r.rows.len(), 1);
    assert_eq!(r.rows[0].line_number(), 1);
}

#[test]
fn regex_escapes_are_untouched_by_literal_expansion() {
    // `\d` is regex syntax, not a string escape: it must survive.
    let r = run_dsl(
        b"code 404\nno digits here\n",
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        "where raw.regex(\"\\d{3}\")",
    );
    assert_eq!(r.rows.len(), 1);
    assert_eq!(r.rows[0].line_number(), 1);
}

// ── N-21: byteLength basis ──────────────────────────────────────────

#[test]
fn byte_length_excludes_the_line_terminator() {
    for content in [
        &b"hello\nworld\n"[..],
        b"hello\r\nworld\r\n",
        b"hello\nworld", // no final newline
    ] {
        let r = run_dsl(
            content,
            Box::new(RawDecoder::new(FileEncoding::Utf8)),
            "where byteLength == 5",
        );
        assert_eq!(
            r.rows.len(),
            2,
            "byteLength must not depend on the terminator: {content:?}"
        );
    }
}

#[test]
fn raw_byte_length_keeps_the_physical_extent() {
    let r = run_dsl(
        b"hello\r\n",
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        "where lineNo == 1 | select byteLength, rawByteLength",
    );
    assert_eq!(r.rows[0].values[0], QueryValue::Integer(5));
    assert_eq!(r.rows[0].values[1], QueryValue::Integer(7));
}

// ── N-22: unknown field diagnostics ─────────────────────────────────

#[test]
fn unknown_field_in_where_errors() {
    let (_f, idx, reader) = setup(b"INFO,200,ok\n");
    let (token, _) = cancel_pair();
    let decoder = DelimitedDecoder::new(FileEncoding::Utf8, ',', Some(level_msg_schema()));
    let err = execute_dsl(
        "where levle == \"INFO\"",
        &idx,
        &reader,
        &decoder,
        &token,
        &mut |_| {},
    )
    .expect_err("a typo must be reported, not silently match nothing");
    assert!(
        err.to_string().contains("levle"),
        "diagnostic should name the field: {err}"
    );
}

#[test]
fn unknown_field_in_where_errors_without_a_schema() {
    let (_f, idx, reader) = setup(b"x\n");
    let (token, _) = cancel_pair();
    assert!(
        execute_dsl(
            "where level == \"INFO\"",
            &idx,
            &reader,
            &RawDecoder::new(FileEncoding::Utf8),
            &token,
            &mut |_| {},
        )
        .is_err()
    );
}

#[test]
fn dynamic_field_sets_are_not_rejected() {
    // Schema-less JSON Lines discovers its keys per row, so a named
    // field cannot be validated up front and must still work.
    let r = run_dsl(
        b"{\"level\":\"ERROR\"}\n{\"level\":\"INFO\"}\n",
        Box::new(JsonlDecoder::new(FileEncoding::Utf8, None)),
        "where level == \"ERROR\"",
    );
    assert_eq!(r.rows.len(), 1);
}

// ── R-2: sort / export stages ───────────────────────────────────────

#[test]
fn sort_orders_rows_by_a_projected_column() {
    let r = run_dsl(
        b"INFO,404,c\nERROR,500,a\nWARN,200,b\n",
        Box::new(DelimitedDecoder::new(
            FileEncoding::Utf8,
            ',',
            Some(level_msg_schema()),
        )),
        "where lineNo >= 1 | select lineNo, statusCode | sort statusCode asc",
    );
    let codes: Vec<&QueryValue> = r.rows.iter().map(|x| &x.values[1]).collect();
    assert_eq!(
        codes,
        vec![
            &QueryValue::Integer(200),
            &QueryValue::Integer(404),
            &QueryValue::Integer(500)
        ]
    );
}

#[test]
fn sort_desc_reverses_the_order_and_streams_sorted_rows() {
    let (_f, idx, reader) = setup(b"a\nb\nc\n");
    let (token, _) = cancel_pair();
    let mut emitted: Vec<u64> = Vec::new();
    execute_dsl(
        "where lineNo >= 1 | sort lineNo desc",
        &idx,
        &reader,
        &RawDecoder::new(FileEncoding::Utf8),
        &token,
        &mut |row| emitted.push(row.line_number()),
    )
    .unwrap();
    // `on_row` must see the SORTED order, not the scan order.
    assert_eq!(emitted, vec![3, 2, 1]);
}

#[test]
fn sort_without_a_select_orders_by_the_underlying_field() {
    // The default projection is `lineNo, raw` even under a schema
    // (spec §9.2), so the key is not a column of the row — the
    // documented `| sort <field>` must still order the result.
    let (_f, idx, reader) = setup(b"INFO,404,c\nERROR,500,a\nWARN,200,b\n");
    let (token, _) = cancel_pair();
    let decoder = DelimitedDecoder::new(FileEncoding::Utf8, ',', Some(level_msg_schema()));
    let mut emitted: Vec<u64> = Vec::new();
    let r = execute_dsl(
        "where lineNo >= 1 | sort statusCode asc",
        &idx,
        &reader,
        &decoder,
        &token,
        &mut |row| emitted.push(row.line_number()),
    )
    .expect("sorting by a field the default projection drops must still work");
    assert_eq!(emitted, vec![3, 1, 2]);
    let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
    assert_eq!(lines, vec![3, 1, 2]);
}

#[test]
fn sort_on_an_unselected_field_errors() {
    let (_f, idx, reader) = setup(b"INFO,200,ok\n");
    let (token, _) = cancel_pair();
    let decoder = DelimitedDecoder::new(FileEncoding::Utf8, ',', Some(level_msg_schema()));
    let err = execute_dsl(
        "where lineNo >= 1 | select lineNo | sort statusCode",
        &idx,
        &reader,
        &decoder,
        &token,
        &mut |_| {},
    )
    .expect_err("sorting by a column that was not selected must be reported");
    assert!(err.to_string().contains("statusCode"), "{err}");
}

#[test]
fn sort_on_an_unknown_field_errors() {
    let (_f, idx, reader) = setup(b"a\n");
    let (token, _) = cancel_pair();
    assert!(
        execute_dsl(
            "where lineNo >= 1 | sort nope",
            &idx,
            &reader,
            &RawDecoder::new(FileEncoding::Utf8),
            &token,
            &mut |_| {},
        )
        .is_err()
    );
}

#[test]
fn export_stage_writes_the_result_rows() {
    let dir = tempfile::TempDir::new().unwrap();
    let out = dir.path().join("hits.csv");
    let (_f, idx, reader) = setup(b"ERROR one\nINFO two\nERROR three\n");
    let (token, _) = cancel_pair();
    let dsl = format!(
        "where raw.contains(\"ERROR\") | select lineNo, raw | export \"{}\"",
        out.display()
    );
    execute_dsl(
        &dsl,
        &idx,
        &reader,
        &RawDecoder::new(FileEncoding::Utf8),
        &token,
        &mut |_| {},
    )
    .unwrap();

    let text = std::fs::read_to_string(&out).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "lineNo,raw");
    assert_eq!(lines[1], "1,ERROR one");
    assert_eq!(lines[2], "3,ERROR three");
}

// ── N-24: stage order is the written order ──────────────────────────

/// `where A | limit N | where B` must filter the FIRST N rows matching
/// A by B — not run `where A && B` and then take N.
#[test]
fn stages_evaluate_in_written_order() {
    let content = b"a1\na2\nb3\na4\nb5\na6\n";
    let r = run_dsl(
        content,
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        "where raw.contains(\"a\") | limit 2 | where raw.contains(\"4\")",
    );
    // `where a` → lines 1,2,4,6; `limit 2` → lines 1,2; `where 4` → none.
    assert!(
        r.rows.is_empty(),
        "the second where must see only the limited rows, got {:?}",
        r.rows.iter().map(|x| x.line_number()).collect::<Vec<_>>()
    );

    // The reordered spelling is a different query and still works.
    let r = run_dsl(
        content,
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        "where raw.contains(\"a\") | where raw.contains(\"4\") | limit 2",
    );
    let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
    assert_eq!(lines, vec![4]);
}

#[test]
fn limit_before_where_caps_the_scan_not_the_matches() {
    let r = run_dsl(
        b"x\nERROR one\nx\nERROR two\n",
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        "limit 2 | where raw.contains(\"ERROR\")",
    );
    // First two lines only; just one of them is an ERROR.
    let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
    assert_eq!(lines, vec![2]);
}

#[test]
fn two_limits_apply_in_sequence() {
    let r = run_dsl(
        b"a\nb\nc\nd\ne\n",
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        "where lineNo >= 1 | limit 3 | limit 2",
    );
    assert_eq!(r.rows.len(), 2);
}

#[test]
fn where_after_select_cannot_name_a_dropped_column() {
    let (_f, idx, reader) = setup(b"INFO,200,ok\n");
    let (token, _) = cancel_pair();
    let decoder = DelimitedDecoder::new(FileEncoding::Utf8, ',', Some(level_msg_schema()));
    let err = execute_dsl(
        "select lineNo | where level == \"INFO\"",
        &idx,
        &reader,
        &decoder,
        &token,
        &mut |_| {},
    )
    .expect_err("a column dropped by `select` must not silently match nothing");
    assert!(err.to_string().contains("level"), "{err}");
}

#[test]
fn where_before_select_still_sees_every_column() {
    let r = run_dsl(
        b"INFO,200,ok\nERROR,500,boom\n",
        Box::new(DelimitedDecoder::new(
            FileEncoding::Utf8,
            ',',
            Some(level_msg_schema()),
        )),
        "where level == \"ERROR\" | select lineNo",
    );
    assert_eq!(r.columns, vec!["lineNo"]);
    assert_eq!(r.rows.len(), 1);
}

#[test]
fn a_second_sort_is_primary_and_the_first_breaks_ties() {
    let r = run_dsl(
        b"b,2,x\na,2,x\nc,1,x\n",
        Box::new(DelimitedDecoder::new(
            FileEncoding::Utf8,
            ',',
            Some(level_msg_schema()),
        )),
        "where lineNo >= 1 | sort level asc | sort statusCode asc",
    );
    // statusCode ascending → line 3 (1) first; the level sort orders the
    // two remaining rows a, b.
    let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
    assert_eq!(lines, vec![3, 2, 1]);
}

#[test]
fn a_where_after_context_filters_the_expanded_rows() {
    let r = run_dsl(
        b"a\nERROR\nc\n",
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        "where raw.contains(\"ERROR\") | context before 1 after 1 | where lineNo >= 2",
    );
    let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
    assert_eq!(lines, vec![2, 3]);
}

// ── N-26: one read + decode per line ────────────────────────────────

/// Counts `decode_row` calls. Every decode is paired with exactly one
/// `read_raw`, so this measures the read count too.
struct CountingDecoder {
    inner: RawDecoder,
    decodes: std::sync::atomic::AtomicUsize,
}

impl CountingDecoder {
    fn new() -> Self {
        Self {
            inner: RawDecoder::new(FileEncoding::Utf8),
            decodes: std::sync::atomic::AtomicUsize::new(0),
        }
    }
    fn count(&self) -> usize {
        self.decodes.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl RowDecoder for CountingDecoder {
    fn decode_row(&self, raw: &[u8]) -> Result<DecodedRow, LogViewError> {
        self.decodes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.inner.decode_row(raw)
    }
    fn schema(&self) -> Option<&LogSchema> {
        self.inner.schema()
    }
    fn policy(&self) -> crate::types::DecoderPolicy {
        self.inner.policy()
    }
    fn known_field_names(&self) -> Option<Vec<String>> {
        self.inner.known_field_names()
    }
}

fn decode_count_for(content: &[u8], dsl: &str) -> (usize, usize) {
    let (_f, idx, reader) = setup(content);
    let (token, _) = cancel_pair();
    let decoder = CountingDecoder::new();
    let r = execute_dsl(dsl, &idx, &reader, &decoder, &token, &mut |_| {}).unwrap();
    (decoder.count(), r.rows.len())
}

#[test]
fn each_line_is_decoded_once() {
    // 6 lines, 3 of them matching: the emit pass used to decode the
    // matches a SECOND time (N-26).
    let (decodes, rows) = decode_count_for(
        b"ERROR a\nx\nERROR b\nx\nERROR c\nx\n",
        "where raw.contains(\"ERROR\")",
    );
    assert_eq!(rows, 3);
    assert_eq!(decodes, 6, "one decode per scanned line, no re-read");
}

#[test]
fn context_lines_come_from_the_scan_not_a_second_read() {
    let (decodes, rows) = decode_count_for(
        b"a\nb\nERROR\nd\ne\nf\n",
        "where raw.contains(\"ERROR\") | context before 2 after 2",
    );
    assert_eq!(rows, 5);
    assert_eq!(
        decodes, 6,
        "the context window was already decoded during the scan"
    );
}

#[test]
fn a_saturated_limit_stops_the_scan_early() {
    let (decodes, rows) = decode_count_for(
        b"hit\nhit\nhit\nhit\nhit\nhit\n",
        "where raw.contains(\"hit\") | limit 2",
    );
    assert_eq!(rows, 2);
    // Line 3 is the one that finds the limit full and stops the scan.
    assert!(
        decodes <= 3,
        "scan must stop at the limit, decoded {decodes}"
    );
}

#[test]
fn an_export_before_a_limit_still_receives_every_row() {
    // The scan cut-off is an optimization: `export | limit` must write
    // the whole file, not just the rows the limit happened to let past.
    let dir = tempfile::TempDir::new().unwrap();
    let out = dir.path().join("all.csv");
    let r = run_dsl(
        b"l1\nl2\nl3\nl4\nl5\nl6\n",
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        &format!("export \"{}\" | limit 2", out.display()),
    );
    assert_eq!(r.rows.len(), 2, "the limit still caps the visible rows");
    let written = std::fs::read_to_string(&out).unwrap();
    let lines: Vec<&str> = written.lines().skip(1).collect();
    assert_eq!(lines.len(), 6, "export was truncated: {written}");
}

#[test]
fn an_export_writes_the_projection_in_effect_at_its_own_position() {
    // `export | select lineNo` exports the DEFAULT projection; the row
    // values must line up with the header the export writes, not with
    // the query's final one.
    let dir = tempfile::TempDir::new().unwrap();
    let out = dir.path().join("out.csv");
    let r = run_dsl(
        b"aaa\nbbb\n",
        Box::new(RawDecoder::new(FileEncoding::Utf8)),
        &format!("export \"{}\" | select lineNo", out.display()),
    );
    assert_eq!(r.columns, vec!["lineNo"]);
    let written = std::fs::read_to_string(&out).unwrap();
    assert_eq!(
        written.lines().collect::<Vec<_>>(),
        vec!["lineNo,raw", "1,aaa", "2,bbb"],
        "exported cells must match the exported header"
    );
}

// ── N-25: bare datetime literals follow the log's offset ────────────

fn ts_schema() -> LogSchema {
    LogSchema {
        name: "ts".into(),
        format: "csv".into(),
        encoding: None,
        delimiter: Some(','),
        columns: vec![
            SchemaField {
                name: "timestamp".into(),
                field_type: FieldType::DateTime,
            },
            SchemaField {
                name: "message".into(),
                field_type: FieldType::String,
            },
        ],
        metadata: BTreeMap::new(),
    }
}

/// `+09:00` log, `between "2026-04-01" and "2026-04-02"`: the window is
/// midnight-to-midnight IN THE LOG'S timezone. Under the old UTC-fixed
/// reading it was shifted nine hours, so the 2026-04-01T00:30+09:00 line
/// fell outside and the 2026-04-02T08:00+09:00 line fell inside.
#[test]
fn a_bare_datetime_literal_follows_the_log_offset() {
    let r = run_dsl(
        "2026-03-31T23:30:00+09:00,before\n\
             2026-04-01T00:30:00+09:00,inside-start\n\
             2026-04-01T23:00:00+09:00,inside-end\n\
             2026-04-02T08:00:00+09:00,after\n"
            .as_bytes(),
        Box::new(DelimitedDecoder::new(
            FileEncoding::Utf8,
            ',',
            Some(ts_schema()),
        )),
        "where timestamp between \"2026-04-01\" and \"2026-04-02\"",
    );
    let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
    assert_eq!(lines, vec![2, 3]);
}

#[test]
fn an_offset_bearing_literal_stays_absolute() {
    let r = run_dsl(
        "2026-04-01T00:30:00+09:00,jst-morning\n\
             2026-04-01T00:30:00+00:00,utc-morning\n"
            .as_bytes(),
        Box::new(DelimitedDecoder::new(
            FileEncoding::Utf8,
            ',',
            Some(ts_schema()),
        )),
        // 2026-03-31T16:00Z — after the JST line (15:30Z), before the UTC one.
        "where timestamp >= \"2026-03-31T16:00:00Z\"",
    );
    let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
    assert_eq!(lines, vec![2]);
}

#[test]
fn a_naive_log_timestamp_still_compares_against_a_bare_literal() {
    let r = run_dsl(
        "2026-04-01 00:30:00,inside\n2026-04-02 00:30:00,after\n".as_bytes(),
        Box::new(DelimitedDecoder::new(
            FileEncoding::Utf8,
            ',',
            Some(ts_schema()),
        )),
        "where timestamp between \"2026-04-01\" and \"2026-04-02\"",
    );
    let lines: Vec<u64> = r.rows.iter().map(|x| x.line_number()).collect();
    assert_eq!(lines, vec![1]);
}

#[test]
fn empty_dsl_returns_error() {
    let (_f, idx, reader) = setup(b"x\n");
    let (token, _) = cancel_pair();
    let res = execute_dsl(
        "",
        &idx,
        &reader,
        &RawDecoder::new(FileEncoding::Utf8),
        &token,
        &mut |_| {},
    );
    assert!(res.is_err());
}
