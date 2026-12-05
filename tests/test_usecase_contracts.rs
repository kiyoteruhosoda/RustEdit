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

use std::{io::Write, path::Path};

use tempfile::{NamedTempFile, TempDir};

use rust_log_view::{
    application::{CommandBus, CommandRequest, SearchQueryCommand},
    domain::{
        filter_pipeline::{AppliedFilter, FilterStage},
        log_file::LogFile,
        schema::{FieldType, LogSchema, SchemaField},
    },
    infra::{
        cache::sqlite_cache::SqliteCache,
        decoder::{DelimitedDecoder, RowDecoder},
        encoding::{DefaultEncodingPort, EncodingPort, decode_bytes},
        search_engine::{SearchEngine, SearchStrategy, cancel_pair},
    },
    types::{FileEncoding, SearchPattern, SearchQuery},
};

fn fixtures() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures"))
}

fn make_cache(dir: &TempDir) -> SqliteCache {
    SqliteCache::new(dir.path().join("test.db")).unwrap()
}

fn write_temp(content: &[u8]) -> NamedTempFile {
    let mut f = NamedTempFile::new().unwrap();
    f.write_all(content).unwrap();
    f.flush().unwrap();
    f
}

#[test]
fn contract_dsl_execution_through_row_decoder_trait() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let f = write_temp(b"INFO,200,ok\nERROR,500,boom\nERROR,503,timeout\n");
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

    let decoder: Box<dyn RowDecoder> =
        Box::new(DelimitedDecoder::new(FileEncoding::Utf8, ',', Some(schema)));
    let (token, _) = cancel_pair();
    let mut rows = vec![];

    let result = log
        .execute_query(
            "where level == \"ERROR\" && statusCode >= 500 | select lineNo, level, statusCode",
            decoder.as_ref(),
            &token,
            &mut |row| rows.push(row.clone()),
        )
        .unwrap();

    assert_eq!(rows.len(), 2);
    assert_eq!(result.columns, vec!["lineNo", "level", "statusCode"]);
}

#[test]
fn contract_search_through_search_strategy_trait() {
    let tmp = TempDir::new().unwrap();
    let cache = make_cache(&tmp);
    let path = fixtures().join("utf8_basic.log");
    let log = LogFile::open(&path, Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();

    let strategy: Box<dyn SearchStrategy> = Box::new(SearchEngine);
    let (token, _) = cancel_pair();
    let query = SearchQuery {
        pattern: SearchPattern::Contains("ERROR".into()),
        line_range: None,
        offset_range: None,
        case_sensitive: true,
        options: Default::default(),
    };

    let mut observed = vec![];
    let result = strategy
        .search(&log.index, log.reader(), &query, &token, &mut |m| {
            observed.push(m.line_number)
        })
        .unwrap();

    assert_eq!(observed.len(), 2);
    assert_eq!(result.match_count, 2);
}

#[test]
fn contract_reencode_through_encoding_port() {
    let port: Box<dyn EncodingPort> = Box::new(DefaultEncodingPort);
    let raw = b"hello\n";

    let via_port = port.decode(raw, FileEncoding::Utf8).unwrap();
    let via_function = decode_bytes(raw, FileEncoding::Utf8).unwrap();

    assert_eq!(via_port.text, via_function.text);
    assert_eq!(via_port.failure_state, via_function.failure_state);
}

#[test]
fn contract_ui_command_request_for_search_matches_direct_query_contract() {
    let query = SearchQuery {
        pattern: SearchPattern::Contains("ERROR".into()),
        line_range: None,
        offset_range: None,
        case_sensitive: true,
        options: Default::default(),
    };
    let request = CommandRequest::ExecuteSearch(SearchQueryCommand {
        query: query.clone(),
        initial_filter: AppliedFilter {
            stage: FilterStage::Contains {
                pattern: "ERROR".into(),
                case_sensitive: true,
                options: Default::default(),
            },
            label: "contains: ERROR".into(),
        },
        description: "contains: ERROR".into(),
    });

    let dispatched = CommandBus::dispatch(request).unwrap();
    assert!(dispatched.view_model.error_kind.is_none());

    match query.pattern {
        SearchPattern::Contains(v) => assert_eq!(v, "ERROR"),
        _ => panic!("unexpected pattern"),
    }
}
