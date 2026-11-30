use crate::{
    domain::row_handle::RowHandle,
    error::LogViewError,
    infra::reader::FileReader,
    types::{ContextBlock, ContextConfig, ContextLine, ExtractionResult, LineIndex, SearchMatch},
};

pub struct ContextExtractor;

impl ContextExtractor {
    /// Build an `ExtractionResult` from a list of search matches with before/after context.
    ///
    /// Overlapping context windows are merged into a single `ContextBlock`.
    pub fn extract(
        index: &LineIndex,
        reader: &FileReader,
        matches: &[SearchMatch],
        config: &ContextConfig,
        query_description: String,
    ) -> Result<ExtractionResult, LogViewError> {
        if matches.is_empty() {
            return Ok(ExtractionResult {
                source_file: index.file_path.clone(),
                query_description,
                context: config.clone(),
                blocks: vec![],
                total_matches: 0,
            });
        }

        let merged = merged_windows(index, matches, config);

        // Build ContextBlocks
        let mut blocks = Vec::with_capacity(merged.len());
        for (block_start, block_end) in merged {
            let lines = collect_lines(index, reader, matches, block_start, block_end)?;
            blocks.push(ContextBlock {
                start_line: block_start,
                end_line: block_end,
                lines,
            });
        }

        Ok(ExtractionResult {
            source_file: index.file_path.clone(),
            query_description,
            context: config.clone(),
            blocks,
            total_matches: matches.len() as u64,
        })
    }

    /// Stream context lines to `sink` one at a time, in ascending line
    /// order, WITHOUT materializing an `ExtractionResult`. This is the
    /// export path for large result sets (S-10 / roadmap item 16): peak
    /// memory is one line, not the whole context expansion.
    ///
    /// Returns the number of lines emitted.
    pub fn stream(
        index: &LineIndex,
        reader: &FileReader,
        matches: &[SearchMatch],
        config: &ContextConfig,
        sink: &mut dyn FnMut(&ContextLine) -> Result<(), LogViewError>,
    ) -> Result<u64, LogViewError> {
        if matches.is_empty() {
            return Ok(0);
        }
        let merged = merged_windows(index, matches, config);

        let mut emitted = 0u64;
        for (block_start, block_end) in merged {
            for line_no in block_start..=block_end {
                let Some(line) = build_context_line(index, reader, matches, line_no)? else {
                    break;
                };
                sink(&line)?;
                emitted += 1;
            }
        }
        Ok(emitted)
    }
}

/// Compute the merged 1-based line windows (before/after context around
/// each match). THE single definition of the clamping rules — `extract`
/// (the on-screen context view) and `stream` (file export) both derive
/// their line sets from here, so they can never disagree on which lines a
/// given before/after setting includes.
///
/// `saturating_add`: `config.after` comes from a free-text UI field with
/// no upper clamp, so `line + after` must not be allowed to overflow
/// (wrap-around makes end < start and silently drops the match line).
fn merged_windows(
    index: &LineIndex,
    matches: &[SearchMatch],
    config: &ContextConfig,
) -> Vec<(u64, u64)> {
    let windows: Vec<(u64, u64)> = matches
        .iter()
        .map(|m| {
            let start = m.line_number().saturating_sub(config.before);
            let end = m
                .line_number()
                .saturating_add(config.after)
                .min(index.total_lines);
            (start.max(1), end)
        })
        .collect();
    merge_windows(windows)
}

/// Merge overlapping or adjacent (start, end) ranges. Input need not be sorted.
fn merge_windows(mut windows: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    if windows.is_empty() {
        return vec![];
    }
    windows.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(windows.len());
    merged.push(windows[0]);
    for (start, end) in windows.into_iter().skip(1) {
        let last = merged.last_mut().unwrap();
        if start <= last.1 + 1 {
            // Overlapping or adjacent — extend
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
}

/// Collect decoded ContextLines for line numbers [block_start, block_end].
fn collect_lines(
    index: &LineIndex,
    reader: &FileReader,
    matches: &[SearchMatch],
    block_start: u64,
    block_end: u64,
) -> Result<Vec<ContextLine>, LogViewError> {
    let mut lines = Vec::new();
    for line_no in block_start..=block_end {
        let Some(line) = build_context_line(index, reader, matches, line_no)? else {
            break;
        };
        lines.push(line);
    }
    Ok(lines)
}

/// Read + decode a single line and pair it with its match info. Returns
/// `Ok(None)` when `line_no` is past the end of the index.
fn build_context_line(
    index: &LineIndex,
    reader: &FileReader,
    matches: &[SearchMatch],
    line_no: u64,
) -> Result<Option<ContextLine>, LogViewError> {
    let entry = match index.get(line_no) {
        Some(e) => e,
        None => return Ok(None),
    };
    let content = reader.read_line(&entry)?;
    // `matches` is in ascending line order (scan order, and every
    // filter preserves order), so binary search replaces the per-line
    // linear scan that made context extraction quadratic (S-6).
    let match_info = matches
        .binary_search_by_key(&line_no, |m| m.line_number())
        .ok()
        .map(|i| &matches[i]);
    let (is_match, match_spans) = match match_info {
        Some(m) => (true, m.match_spans.clone()),
        None => (false, vec![]),
    };
    Ok(Some(ContextLine {
        row: RowHandle::new(0, line_no, entry.byte_offset(), 0),
        byte_len: entry.byte_len,
        content,
        is_match,
        match_spans,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        infra::{index_builder::IndexBuilder, reader::FileReader},
        types::{FileEncoding, SearchMatch},
    };
    use std::io::Write;
    use tempfile::NamedTempFile;

    fn setup(content: &[u8]) -> (NamedTempFile, LineIndex, FileReader) {
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(content).unwrap();
        f.flush().unwrap();
        let index = IndexBuilder::build(f.path(), Some(FileEncoding::Utf8), |_| {}).unwrap();
        let reader = FileReader::open(f.path(), FileEncoding::Utf8).unwrap();
        (f, index, reader)
    }

    fn make_match(line_number: u64, index: &LineIndex) -> SearchMatch {
        let entry = index.get(line_number).unwrap();
        SearchMatch {
            line_number,
            byte_offset: entry.byte_offset(),
            row: entry.row,
            byte_len: entry.byte_len,
            line_content: format!("line {line_number}\n"),
            match_spans: vec![(0, 4)],
        }
    }

    fn cfg(before: u64, after: u64) -> ContextConfig {
        ContextConfig { before, after }
    }

    // 10-line test file
    const TEN_LINES: &[u8] =
        b"line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nline10\n";

    #[test]
    fn single_match_before_after() {
        let (_f, index, reader) = setup(TEN_LINES);
        let matches = vec![make_match(5, &index)];
        let result =
            ContextExtractor::extract(&index, &reader, &matches, &cfg(2, 2), "q".into()).unwrap();

        assert_eq!(result.blocks.len(), 1);
        let block = &result.blocks[0];
        assert_eq!(block.start_line, 3);
        assert_eq!(block.end_line, 7);
        assert_eq!(block.lines.len(), 5);
    }

    #[test]
    fn is_match_flag_correct() {
        let (_f, index, reader) = setup(TEN_LINES);
        let matches = vec![make_match(5, &index)];
        let result =
            ContextExtractor::extract(&index, &reader, &matches, &cfg(1, 1), "q".into()).unwrap();

        let lines = &result.blocks[0].lines;
        assert!(!lines[0].is_match); // line 4
        assert!(lines[1].is_match); // line 5 — the match
        assert!(!lines[2].is_match); // line 6
    }

    #[test]
    fn overlapping_windows_merged() {
        let (_f, index, reader) = setup(TEN_LINES);
        // Matches at lines 3 and 5, with before=2/after=2
        // Window for line 3: [1,5]; window for line 5: [3,7] → merged [1,7]
        let matches = vec![make_match(3, &index), make_match(5, &index)];
        let result =
            ContextExtractor::extract(&index, &reader, &matches, &cfg(2, 2), "q".into()).unwrap();

        assert_eq!(result.blocks.len(), 1, "overlapping ranges must be merged");
        let block = &result.blocks[0];
        assert_eq!(block.start_line, 1);
        assert_eq!(block.end_line, 7);
    }

    #[test]
    fn non_overlapping_windows_produce_separate_blocks() {
        let (_f, index, reader) = setup(TEN_LINES);
        // Match at line 1 with after=1 → window [1,2]
        // Match at line 9 with before=1 → window [8,10]
        let matches = vec![make_match(1, &index), make_match(9, &index)];
        let result =
            ContextExtractor::extract(&index, &reader, &matches, &cfg(1, 1), "q".into()).unwrap();

        assert_eq!(result.blocks.len(), 2);
    }

    #[test]
    fn boundary_before_file_start_clamped() {
        let (_f, index, reader) = setup(TEN_LINES);
        // Match at line 1 with before=5 — should start at 1, not underflow
        let matches = vec![make_match(1, &index)];
        let result =
            ContextExtractor::extract(&index, &reader, &matches, &cfg(5, 0), "q".into()).unwrap();

        assert_eq!(result.blocks[0].start_line, 1);
    }

    #[test]
    fn boundary_after_file_end_clamped() {
        let (_f, index, reader) = setup(TEN_LINES);
        let matches = vec![make_match(10, &index)];
        let result =
            ContextExtractor::extract(&index, &reader, &matches, &cfg(0, 5), "q".into()).unwrap();

        assert_eq!(result.blocks[0].end_line, 10);
    }

    #[test]
    fn huge_after_saturates_instead_of_overflowing() {
        // `after` comes from an unclamped UI field: u64::MAX must clamp to
        // EOF, not wrap around (which made end < start and silently
        // dropped the match line in release builds).
        let (_f, index, reader) = setup(TEN_LINES);
        let matches = vec![make_match(5, &index)];
        let result =
            ContextExtractor::extract(&index, &reader, &matches, &cfg(0, u64::MAX), "q".into())
                .unwrap();
        assert_eq!(result.blocks.len(), 1);
        assert_eq!(result.blocks[0].start_line, 5);
        assert_eq!(result.blocks[0].end_line, 10);

        let mut streamed = 0u64;
        ContextExtractor::stream(&index, &reader, &matches, &cfg(0, u64::MAX), &mut |_| {
            streamed += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(streamed, 6, "lines 5..=10");
    }

    #[test]
    fn no_matches_returns_empty_blocks() {
        let (_f, index, reader) = setup(TEN_LINES);
        let result =
            ContextExtractor::extract(&index, &reader, &[], &cfg(2, 2), "q".into()).unwrap();
        assert_eq!(result.blocks.len(), 0);
        assert_eq!(result.total_matches, 0);
    }

    #[test]
    fn total_matches_count_correct() {
        let (_f, index, reader) = setup(TEN_LINES);
        let matches = vec![make_match(2, &index), make_match(8, &index)];
        let result =
            ContextExtractor::extract(&index, &reader, &matches, &cfg(0, 0), "q".into()).unwrap();
        assert_eq!(result.total_matches, 2);
    }
}
