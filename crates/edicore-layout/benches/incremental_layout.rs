//! Benchmark for incremental re-layout performance (spec §5.3 / §10 / E-11).
//!
//! Completion condition: `apply` for a one-line edit on a 100,000-line document takes 1ms or less.
//!
//! ```bash
//! cargo bench -p edicore-layout
//! ```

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

use criterion::{criterion_group, criterion_main, BatchSize, Criterion};
use edicore_layout::{
    CharIndex, Document, FontMetrics, LayoutConfig, LayoutEngine, LogicalLine, WrapMode,
};

const LINES: usize = 100_000;

fn big_document() -> Document {
    let mut text = String::with_capacity(LINES * 40);
    for i in 0..LINES {
        // Mix ASCII / Japanese / tabs so the column computation cost is included
        text.push_str(&format!("line {i:06}: 値=\tsome content 日本語テキスト\n"));
    }
    Document::from_text(&text)
}

/// Char index of the start of the line being edited (middle of the document).
fn mid_line_char(doc: &Document) -> CharIndex {
    doc.line_to_char(LogicalLine(u32::try_from(LINES / 2).unwrap_or(0)))
}

fn bench_apply(c: &mut Criterion) {
    let mut group = c.benchmark_group("incremental_layout_100k");
    group.sample_size(50);

    for (name, wrap) in [
        ("nowrap", WrapMode::NoWrap),
        ("wrap_40", WrapMode::FixedColumn(40)),
    ] {
        // Insert one character (line count unchanged). E-11's completion condition is about
        // this case.
        group.bench_function(format!("apply_insert_char_{name}"), |b| {
            b.iter_batched_ref(
                || {
                    let doc = big_document();
                    let config = LayoutConfig {
                        wrap,
                        ..LayoutConfig::default()
                    };
                    let mut eng = LayoutEngine::new(config, FontMetrics::headless());
                    eng.rebuild_all(&doc);
                    let at = mid_line_char(&doc);
                    (doc, eng, at)
                },
                |(doc, eng, at)| {
                    let delta = doc.edit_at(*at..*at, "X", 0);
                    eng.apply(doc, &delta)
                },
                BatchSize::LargeInput,
            );
        });

        // Insert a newline (line count +1). Includes shifting the index of the following lines
        group.bench_function(format!("apply_split_line_{name}"), |b| {
            b.iter_batched_ref(
                || {
                    let doc = big_document();
                    let config = LayoutConfig {
                        wrap,
                        ..LayoutConfig::default()
                    };
                    let mut eng = LayoutEngine::new(config, FontMetrics::headless());
                    eng.rebuild_all(&doc);
                    let at = mid_line_char(&doc);
                    (doc, eng, at)
                },
                |(doc, eng, at)| {
                    let delta = doc.edit_at(*at..*at, "\n", 0);
                    eng.apply(doc, &delta)
                },
                BatchSize::LargeInput,
            );
        });
    }

    group.finish();
}

criterion_group!(benches, bench_apply);
criterion_main!(benches);
