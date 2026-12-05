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

/// End-to-end integration tests for the DSL pipeline language.
use std::io::Write;
use tempfile::{NamedTempFile, TempDir};

use rust_log_view::{
    domain::{
        log_file::LogFile,
        schema::{FieldType, LogSchema, SchemaField},
    },
    infra::{
        cache::sqlite_cache::SqliteCache,
        decoder::{DelimitedDecoder, JsonlDecoder, RawDecoder},
        search_engine::cancel_pair,
    },
    types::{FileEncoding, QueryValue},
};

fn write_temp(content: &[u8]) -> NamedTempFile {
    let mut f = NamedTempFile::new().unwrap();
    f.write_all(content).unwrap();
    f.flush().unwrap();
    f
}

fn make_cache(dir: &TempDir) -> SqliteCache {
    SqliteCache::new(dir.path().join("test.db")).unwrap()
}

#[test]
fn dsl_raw_contains_with_context_and_select() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let f = write_temp(
        b"INFO start\nDEBUG step\nERROR boom\nINFO mid\nINFO end\nERROR fatal\nINFO trail\n",
    );
    let log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
    let decoder = RawDecoder::new(FileEncoding::Utf8);
    let (token, _) = cancel_pair();

    let mut emitted: Vec<u64> = vec![];
    let result = log
        .execute_query(
            "where raw.contains(\"ERROR\")\n| context before 1 after 1\n| select lineNo, raw",
            &decoder,
            &token,
            &mut |row| emitted.push(row.line_number),
        )
        .unwrap();

    // Matches: lines 3 + 6 → windows [2,4] + [5,7] → [2,7]
    assert_eq!(emitted, vec![2, 3, 4, 5, 6, 7]);
    assert_eq!(result.columns, vec!["lineNo", "raw"]);
    assert!(result.rows.iter().any(|r| match &r.values[1] {
        QueryValue::String(s) => s.contains("ERROR boom"),
        _ => false,
    }));
}

#[test]
fn dsl_typed_compare_with_csv_schema() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let f = write_temp(b"INFO,200,ok\nERROR,500,boom\nWARN,404,slow\nERROR,503,timeout\n");
    let log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();

    let schema = LogSchema {
        name: "csv".into(),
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
        metadata: Default::default(),
    };
    let decoder = DelimitedDecoder::new(FileEncoding::Utf8, ',', Some(schema));
    let (token, _) = cancel_pair();

    let mut emitted = vec![];
    let _ = log
        .execute_query(
            "where level == \"ERROR\" && statusCode >= 500 | select lineNo, level, statusCode, message",
            &decoder,
            &token,
            &mut |row| emitted.push(row.clone()),
        )
        .unwrap();

    assert_eq!(emitted.len(), 2);
    assert_eq!(
        emitted[0].get("statusCode").unwrap(),
        &QueryValue::Integer(500)
    );
    assert_eq!(
        emitted[1].get("statusCode").unwrap(),
        &QueryValue::Integer(503)
    );
    assert_eq!(
        emitted[0].get("level").unwrap(),
        &QueryValue::String("ERROR".into())
    );
}

#[test]
fn dsl_jsonl_typed_decoder() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let f = write_temp(
        b"{\"level\":\"INFO\",\"statusCode\":200,\"elapsedMs\":12.5}\n\
        {\"level\":\"ERROR\",\"statusCode\":500,\"elapsedMs\":1500.5}\n\
        {\"level\":\"WARN\",\"statusCode\":404,\"elapsedMs\":50.0}\n",
    );
    let log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();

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
            SchemaField {
                name: "elapsedMs".into(),
                field_type: FieldType::Decimal,
            },
        ],
        metadata: Default::default(),
    };
    let decoder = JsonlDecoder::new(FileEncoding::Utf8, Some(schema));
    let (token, _) = cancel_pair();

    let mut rows = vec![];
    let _ = log
        .execute_query(
            "where elapsedMs > 100.0 | select lineNo, level, elapsedMs",
            &decoder,
            &token,
            &mut |row| rows.push(row.clone()),
        )
        .unwrap();

    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].get("elapsedMs").unwrap(),
        &QueryValue::Decimal(1500.5)
    );
}

#[test]
fn dsl_null_check_for_unparseable_typed_field() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let f = write_temp(b"INFO,200,ok\nDEBUG,abc,unset\nERROR,500,boom\n");
    let log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
    let schema = LogSchema {
        name: "csv".into(),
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
        metadata: Default::default(),
    };
    let decoder = DelimitedDecoder::new(FileEncoding::Utf8, ',', Some(schema));
    let (token, _) = cancel_pair();

    let mut hits: Vec<u64> = vec![];
    let _ = log
        .execute_query("where statusCode.isNull()", &decoder, &token, &mut |row| {
            hits.push(row.line_number)
        })
        .unwrap();
    assert_eq!(hits, vec![2]);
}

#[test]
fn dsl_lineno_range_with_regex() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let mut content = Vec::new();
    for i in 1..=20 {
        if i % 5 == 0 {
            content.extend_from_slice(format!("line{i} ERROR\n").as_bytes());
        } else if i % 7 == 0 {
            content.extend_from_slice(format!("line{i} WARN\n").as_bytes());
        } else {
            content.extend_from_slice(format!("line{i} info\n").as_bytes());
        }
    }
    let f = write_temp(&content);
    let log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
    let decoder = RawDecoder::new(FileEncoding::Utf8);
    let (token, _) = cancel_pair();

    let mut hits: Vec<u64> = vec![];
    let _ = log
        .execute_query(
            "where lineNo >= 5 && lineNo <= 15 && raw.regex(\"ERROR|WARN\")",
            &decoder,
            &token,
            &mut |row| hits.push(row.line_number),
        )
        .unwrap();
    // ERROR at 5,10,15;  WARN at 7,14
    assert_eq!(hits, vec![5, 7, 10, 14, 15]);
}

#[test]
fn dsl_limit_caps_match_count_then_context_expands() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let f = write_temp(b"x\nERROR\nx\nERROR\nx\nERROR\nx\nERROR\nx\n");
    let log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
    let decoder = RawDecoder::new(FileEncoding::Utf8);
    let (token, _) = cancel_pair();

    let mut emitted = vec![];
    let _ = log
        .execute_query(
            "where raw.contains(\"ERROR\") | limit 2 | context before 1 after 1",
            &decoder,
            &token,
            &mut |row| emitted.push(row.line_number),
        )
        .unwrap();
    // First 2 ERROR matches: lines 2, 4. Windows [1,3] + [3,5] → merged [1,5]
    assert_eq!(emitted, vec![1, 2, 3, 4, 5]);
}

#[test]
fn dsl_default_select_uses_lineno_and_raw() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let f = write_temp(b"hello\nworld\n");
    let log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
    let decoder = RawDecoder::new(FileEncoding::Utf8);
    let (token, _) = cancel_pair();

    let result = log
        .execute_query("where lineNo >= 1", &decoder, &token, &mut |_| {})
        .unwrap();
    assert_eq!(result.columns, vec!["lineNo", "raw"]);
    assert_eq!(result.rows.len(), 2);
}

#[test]
fn dsl_invalid_syntax_returns_error() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let f = write_temp(b"x\n");
    let log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
    let decoder = RawDecoder::new(FileEncoding::Utf8);
    let (token, _) = cancel_pair();

    let res = log.execute_query("select * from log", &decoder, &token, &mut |_| {});
    assert!(res.is_err());
}

#[test]
fn dsl_accepts_core_pipeline_without_highlight_stage() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let f = write_temp(b"INFO\nERROR\n");
    let log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
    let decoder = RawDecoder::new(FileEncoding::Utf8);
    let (token, _) = cancel_pair();

    let result = log
        .execute_query(
            "where raw.contains(\"ERROR\") | context before 1 after 0 | select lineNo, raw | limit 10",
            &decoder,
            &token,
            &mut |_| {},
        )
        .unwrap();
    assert_eq!(result.rows.len(), 2);
}

#[test]
fn dsl_rejects_highlight_stage_as_unknown_stage() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let f = write_temp(b"ERROR timeout\n");
    let log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
    let decoder = RawDecoder::new(FileEncoding::Utf8);
    let (token, _) = cancel_pair();

    let res = log.execute_query(
        "where raw.contains(\"ERROR\") | highlight regex \"ERROR\"",
        &decoder,
        &token,
        &mut |_| {},
    );
    assert!(res.is_err());
}

#[test]
fn dsl_between_typed_range_filters_lines() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let f = write_temp(b"l1\nl2\nl3\nl4\nl5\n");
    let log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
    let decoder = RawDecoder::new(FileEncoding::Utf8);
    let (token, _) = cancel_pair();

    let mut hits: Vec<u64> = vec![];
    let result = log
        .execute_query(
            "where lineNo between 2 and 4 | select lineNo",
            &decoder,
            &token,
            &mut |row| hits.push(row.line_number()),
        )
        .unwrap();
    assert_eq!(result.rows.len(), 3);
    assert_eq!(hits, vec![2, 3, 4]);
}

#[test]
fn dsl_like_matches_sql_wildcards_against_raw() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let f = write_temp(b"INFO ok\nERROR boom\nERROR timeout\nWARN slow\n");
    let log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
    let decoder = RawDecoder::new(FileEncoding::Utf8);
    let (token, _) = cancel_pair();

    let mut hits: Vec<u64> = vec![];
    let result = log
        .execute_query(r#"where raw like "ERROR%""#, &decoder, &token, &mut |row| {
            hits.push(row.line_number())
        })
        .unwrap();
    assert_eq!(result.rows.len(), 2);
    assert_eq!(hits, vec![2, 3]);
}
