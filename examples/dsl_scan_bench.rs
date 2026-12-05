//! Timing harness for the DSL scan path (N-26).
//!
//! `cargo run --release --example dsl_scan_bench` builds a one-million-line
//! log (200k matches) in the temp directory and times two queries, then
//! measures the work N-26 removed: the second read + decode of every matched
//! line that the old engine performed to build its output rows.
//!
//! Not wired into CI — it is a stopwatch, not an assertion. The invariant it
//! illustrates is covered deterministically by `each_line_is_decoded_once`
//! in `infra::dsl_engine`.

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
use rust_log_view::infra::{
    decoder::RawDecoder, dsl_engine::execute_dsl, index_builder::IndexBuilder, reader::FileReader,
    search_engine::cancel_pair,
};
use rust_log_view::types::FileEncoding;
use std::io::Write;

fn main() {
    let dir = std::env::temp_dir().join("rlv-bench");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("big.log");
    if !path.exists() {
        let mut f = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
        for i in 0..1_000_000u64 {
            if i % 5 == 0 {
                writeln!(
                    f,
                    "2026-04-01T00:00:00+09:00 ERROR request {i} failed after timeout"
                )
                .unwrap();
            } else {
                writeln!(f, "2026-04-01T00:00:00+09:00 INFO  request {i} ok").unwrap();
            }
        }
    }
    let index = IndexBuilder::build(&path, Some(FileEncoding::Utf8), |_| {}).unwrap();
    let reader = FileReader::open(&path, FileEncoding::Utf8).unwrap();
    let decoder = RawDecoder::new(FileEncoding::Utf8);
    for dsl in [
        "where raw.contains(\"ERROR\")",
        "where raw.contains(\"ERROR\") | context before 2 after 2",
    ] {
        let (token, _h) = cancel_pair();
        let start = std::time::Instant::now();
        let mut n = 0u64;
        let r = execute_dsl(dsl, &index, &reader, &decoder, &token, &mut |_| n += 1).unwrap();
        println!(
            "{:>60}  rows={:>7} streamed={:>7} in {:?}",
            dsl,
            r.rows.len(),
            n,
            start.elapsed()
        );
    }

    // Cost of the pass N-26 removed: the old engine read + decoded every
    // matched line a SECOND time to build its row. Measured directly.
    use rust_log_view::infra::decoder::RowDecoder;
    let matched: Vec<usize> = (0..index.len()).filter(|i| i % 5 == 0).collect();
    let start = std::time::Instant::now();
    let mut bytes = 0usize;
    for i in &matched {
        let entry = index.entry_at(*i).unwrap();
        let raw = reader.read_raw(&entry).unwrap();
        bytes += decoder.decode_row(&raw).unwrap().raw_text.len();
    }
    println!(
        "{:>60}  rows={:>7} in {:?} ({bytes} bytes)",
        "[removed second read+decode pass over the matches]",
        matched.len(),
        start.elapsed()
    );
}
