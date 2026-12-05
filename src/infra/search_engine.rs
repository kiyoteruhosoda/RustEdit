use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::{
    domain::filter_pipeline::CompiledFilter,
    error::LogViewError,
    infra::reader::FileReader,
    types::{LineIndex, SearchMatch, SearchPattern, SearchQuery, SearchResult},
};

const CANCEL_CHECK_INTERVAL: u64 = 1000;

/// Hard cap on matches per search. An unbounded search (empty pattern, `.`)
/// on a huge file would otherwise stream millions of `SearchMatch` values
/// into the UI and exhaust memory (S-2). Hitting the cap sets
/// `SearchResult::truncated` so the UI can tell the user the list is
/// incomplete.
pub const MAX_SEARCH_MATCHES: u64 = 1_000_000;

// ── Cancel token ─────────────────────────────────────────────────────────────

/// Given to the background search thread to check for cancellation.
#[derive(Clone)]
pub struct CancelToken(Arc<AtomicBool>);

/// Held by the UI / controller to cancel a running search.
#[derive(Clone)]
pub struct CancelHandle(Arc<AtomicBool>);

impl CancelToken {
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

impl CancelHandle {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Create a linked (token, handle) pair.
pub fn cancel_pair() -> (CancelToken, CancelHandle) {
    let flag = Arc::new(AtomicBool::new(false));
    (CancelToken(Arc::clone(&flag)), CancelHandle(flag))
}

// ── Compiled pattern ─────────────────────────────────────────────────────────

/// Compile the query with the SAME matcher the filter pipeline uses
/// (`CompiledFilter`), so search and filter-within-results can never
/// disagree on case folding or span offsets. Unlike `FilterStage::compile`
/// (which folds errors into `Never`), a bad pattern here is a user-visible
/// error and must propagate.
fn compile_query(query: &SearchQuery) -> Result<CompiledFilter, LogViewError> {
    match &query.pattern {
        SearchPattern::Contains(s) => {
            CompiledFilter::literal_with(s, query.case_sensitive, query.options)
        }
        SearchPattern::Regex(pattern) => {
            CompiledFilter::regex_with(pattern, query.case_sensitive, query.options)
        }
    }
}

// ── Search engine ─────────────────────────────────────────────────────────────

pub struct SearchEngine;

/// Primary polymorphism axis for search behavior.
///
/// The Application layer uses this trait as its boundary; the UI never depends directly on a
/// concrete implementation.
pub trait SearchStrategy: Send + Sync {
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    fn search(
        &self,
        index: &LineIndex,
        reader: &FileReader,
        query: &SearchQuery,
        cancel: &CancelToken,
        on_match: &mut dyn FnMut(&SearchMatch),
    ) -> Result<SearchResult, LogViewError>;
}

impl SearchStrategy for SearchEngine {
    fn search(
        &self,
        index: &LineIndex,
        reader: &FileReader,
        query: &SearchQuery,
        cancel: &CancelToken,
        on_match: &mut dyn FnMut(&SearchMatch),
    ) -> Result<SearchResult, LogViewError> {
        SearchEngine::search(index, reader, query, cancel, on_match)
    }
}

impl SearchEngine {
    /// Execute a search, calling `on_match` for every matching line.
    ///
    /// Returns a `SearchResult` with final counts and the `cancelled` flag.
    pub fn search(
        index: &LineIndex,
        reader: &FileReader,
        query: &SearchQuery,
        cancel: &CancelToken,
        on_match: impl FnMut(&SearchMatch),
    ) -> Result<SearchResult, LogViewError> {
        Self::search_with_limit(index, reader, query, cancel, MAX_SEARCH_MATCHES, on_match)
    }

    /// `search` with an explicit match cap (separated so the truncation
    /// semantics are testable without generating a million-line file).
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    fn search_with_limit(
        index: &LineIndex,
        reader: &FileReader,
        query: &SearchQuery,
        cancel: &CancelToken,
        max_matches: u64,
        mut on_match: impl FnMut(&SearchMatch),
    ) -> Result<SearchResult, LogViewError> {
        let pattern = compile_query(query)?;

        // Determine the line range to scan. `None` means the requested
        // range doesn't intersect the file (or the file is empty) — that
        // is an empty result, not "the closest line".
        let Some((start_idx, end_idx)) = line_range(index, query) else {
            return Ok(SearchResult {
                match_count: 0,
                scanned_lines: 0,
                cancelled: false,
                truncated: false,
            });
        };

        let mut match_count: u64 = 0;
        let mut scanned: u64 = 0;
        let mut truncated = false;

        for idx in start_idx..=end_idx {
            // Periodic cancellation check
            if scanned.is_multiple_of(CANCEL_CHECK_INTERVAL) && cancel.is_cancelled() {
                return Ok(SearchResult {
                    match_count,
                    scanned_lines: scanned,
                    cancelled: true,
                    truncated,
                });
            }

            let Some(entry) = index.entry_at(idx) else {
                break;
            };

            // Apply offset range filter
            if let Some(ref range) = query.offset_range
                && !range.contains(&entry.byte_offset())
            {
                scanned += 1;
                continue;
            }

            let line_text = reader.read_line(&entry)?;
            scanned += 1;

            if pattern.matches(&line_text) {
                let spans = pattern.find_match_ranges(&line_text);
                let m = SearchMatch {
                    line_number: entry.line_number(),
                    byte_offset: entry.byte_offset(),
                    row: entry.row,
                    byte_len: entry.byte_len,
                    line_content: line_text,
                    match_spans: spans,
                };
                on_match(&m);
                match_count += 1;
                if match_count >= max_matches {
                    // Only an incomplete scan is a truncation: when the cap
                    // lands exactly on the last line in range, the list is
                    // complete and must not be reported as cut short.
                    truncated = idx < end_idx;
                    break;
                }
            }
        }

        Ok(SearchResult {
            match_count,
            scanned_lines: scanned,
            cancelled: false,
            truncated,
        })
    }
}

/// Returns (start_index, end_index) into the index for the query's
/// line range, or `None` when the range doesn't intersect the file at all
/// (empty file, or a range that lies entirely past EOF). Only the end is
/// clamped — clamping the start would silently retarget an out-of-range
/// request at the last line.
fn line_range(index: &LineIndex, query: &SearchQuery) -> Option<(usize, usize)> {
    let total = index.len();
    if total == 0 {
        return None;
    }
    let (start_line, end_line) = match &query.line_range {
        None => (1u64, index.total_lines),
        Some(r) => (*r.start(), *r.end()),
    };
    if start_line > total as u64 || end_line < start_line {
        return None;
    }
    let start_idx = start_line.saturating_sub(1) as usize;
    let end_idx = ((end_line.saturating_sub(1)) as usize).min(total - 1);
    Some((start_idx, end_idx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        infra::{index_builder::IndexBuilder, reader::FileReader},
        types::{FileEncoding, SearchPattern, SearchQuery},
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

    /// Run a search collecting the streamed matches (the engine itself no
    /// longer accumulates them — item 12).
    fn search_all(content: &[u8], query: SearchQuery) -> (SearchResult, Vec<SearchMatch>) {
        let (_f, index, reader) = setup(content);
        let (token, _handle) = cancel_pair();
        let mut collected: Vec<SearchMatch> = Vec::new();
        let result = SearchEngine::search(&index, &reader, &query, &token, |m| {
            collected.push(m.clone())
        })
        .unwrap();
        (result, collected)
    }

    fn contains_query(s: &str) -> SearchQuery {
        SearchQuery {
            pattern: SearchPattern::Contains(s.to_string()),
            line_range: None,
            offset_range: None,
            case_sensitive: true,
            options: Default::default(),
        }
    }

    fn regex_query(s: &str) -> SearchQuery {
        SearchQuery {
            pattern: SearchPattern::Regex(s.to_string()),
            line_range: None,
            offset_range: None,
            case_sensitive: true,
            options: Default::default(),
        }
    }

    #[test]
    fn contains_finds_matching_lines() {
        let (result, matches) = search_all(
            b"ERROR: timeout\nINFO: ok\nERROR: retry\n",
            contains_query("ERROR"),
        );
        assert_eq!(result.match_count, 2);
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].line_number(), 1);
        assert_eq!(matches[1].line_number(), 3);
    }

    #[test]
    fn contains_no_match_returns_empty() {
        let (result, matches) =
            search_all(b"INFO: all good\nDEBUG: trace\n", contains_query("ERROR"));
        assert_eq!(matches.len(), 0);
        assert_eq!(result.match_count, 0);
        assert!(!result.cancelled);
    }

    #[test]
    fn contains_match_spans_correct() {
        let (_result, matches) = search_all(b"ERROR: timeout\n", contains_query("ERROR"));
        assert_eq!(matches.len(), 1);
        let spans = &matches[0].match_spans;
        assert!(!spans.is_empty());
        // "ERROR" starts at byte 0 in the decoded line (which includes the newline)
        assert_eq!(spans[0].0, 0);
        assert_eq!(spans[0].1, 5);
    }

    #[test]
    fn regex_finds_pattern() {
        let (result, _) = search_all(
            b"WARN: low\nERROR: high\nINFO: ok\n",
            regex_query("WARN|ERROR"),
        );
        assert_eq!(result.match_count, 2);
    }

    #[test]
    fn regex_invalid_returns_error() {
        let query = regex_query("(unclosed");
        let (_f, index, reader) = setup(b"x\n");
        let (token, _) = cancel_pair();
        let result = SearchEngine::search(&index, &reader, &query, &token, |_| {});
        assert!(result.is_err());
    }

    #[test]
    fn line_range_filters_correctly() {
        let content = b"line1\nline2\nline3\nline4\nline5\n";
        let query = SearchQuery {
            pattern: SearchPattern::Contains("line".to_string()),
            line_range: Some(2..=4),
            offset_range: None,
            case_sensitive: true,
            options: Default::default(),
        };
        let (_result, matches) = search_all(content, query);
        assert_eq!(matches.len(), 3);
        assert_eq!(matches[0].line_number(), 2);
        assert_eq!(matches[2].line_number(), 4);
    }

    #[test]
    fn line_range_past_eof_returns_empty() {
        // A range entirely beyond the file must yield nothing — clamping
        // it to the last line silently searched the wrong line (N-11).
        let query = SearchQuery {
            pattern: SearchPattern::Contains("line".to_string()),
            line_range: Some(100..=200),
            offset_range: None,
            case_sensitive: true,
            options: Default::default(),
        };
        let (result, matches) = search_all(b"line1\nline2\nline3\n", query);
        assert_eq!(matches.len(), 0);
        assert_eq!(result.scanned_lines, 0);
        assert!(!result.cancelled);
    }

    #[test]
    fn line_range_partially_past_eof_clamps_end() {
        let query = SearchQuery {
            pattern: SearchPattern::Contains("line".to_string()),
            line_range: Some(2..=200),
            offset_range: None,
            case_sensitive: true,
            options: Default::default(),
        };
        let (_result, matches) = search_all(b"line1\nline2\nline3\n", query);
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].line_number(), 2);
        assert_eq!(matches[1].line_number(), 3);
    }

    #[test]
    fn cancellation_stops_search() {
        // Build a large enough content that cancel fires
        let mut content = Vec::new();
        for i in 0..3000 {
            content.extend_from_slice(format!("line {i}\n").as_bytes());
        }
        let (_f, index, reader) = setup(&content);
        let (token, handle) = cancel_pair();

        // Cancel immediately
        handle.cancel();

        let result =
            SearchEngine::search(&index, &reader, &contains_query("line"), &token, |_| {}).unwrap();
        assert!(result.cancelled);
        // Should have scanned at most CANCEL_CHECK_INTERVAL lines
        assert!(result.scanned_lines <= CANCEL_CHECK_INTERVAL);
    }

    #[test]
    fn case_insensitive_contains() {
        let query = SearchQuery {
            pattern: SearchPattern::Contains("error".to_string()),
            line_range: None,
            offset_range: None,
            case_sensitive: false,
            options: Default::default(),
        };
        let (_result, matches) = search_all(b"ERROR: timeout\nInfo: ok\n", query);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].line_number(), 1);
    }

    #[test]
    fn case_insensitive_contains_non_ascii() {
        // C-1 regression: a lowercased needle + ASCII-only folding never
        // matched non-ASCII uppercase like "Ä".
        let query = SearchQuery {
            pattern: SearchPattern::Contains("ä".to_string()),
            line_range: None,
            offset_range: None,
            case_sensitive: false,
            options: Default::default(),
        };
        let (_result, matches) = search_all("FÄHRE kaputt\nnothing here\n".as_bytes(), query);
        assert_eq!(matches.len(), 1);
        let m = &matches[0];
        // Spans are byte offsets into the original decoded line.
        let (s, e) = m.match_spans[0];
        assert_eq!(&m.line_content[s..e], "Ä");
    }

    #[test]
    fn cap_reached_mid_scan_reports_truncated() {
        let (_f, index, reader) = setup(b"hit\nhit\nhit\nhit\n");
        let (token, _) = cancel_pair();
        let result = SearchEngine::search_with_limit(
            &index,
            &reader,
            &contains_query("hit"),
            &token,
            2,
            |_| {},
        )
        .unwrap();
        assert_eq!(result.match_count, 2);
        assert!(result.truncated, "lines remained — list is incomplete");
    }

    #[test]
    fn cap_landing_on_last_line_is_not_truncated() {
        // Exactly-at-cap on the final line: the list is complete, so
        // reporting it as truncated would be a false claim.
        let (_f, index, reader) = setup(b"hit\nhit\n");
        let (token, _) = cancel_pair();
        let result = SearchEngine::search_with_limit(
            &index,
            &reader,
            &contains_query("hit"),
            &token,
            2,
            |_| {},
        )
        .unwrap();
        assert_eq!(result.match_count, 2);
        assert!(!result.truncated, "cap == total matches on last line");
    }

    #[test]
    fn zero_matches_no_panic() {
        let (result, matches) = search_all(b"", contains_query("x"));
        assert_eq!(matches.len(), 0);
        assert!(!result.truncated);
        assert!(!result.cancelled);
    }
}
