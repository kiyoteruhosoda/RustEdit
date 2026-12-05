use std::path::{Path, PathBuf};

use crate::{
    error::LogViewError,
    infra::{
        cache::CacheBackend,
        context_extractor::ContextExtractor,
        decoder::RowDecoder,
        dsl_engine,
        encoding::detect_encoding,
        index_builder::{IndexBuilder, IndexTail, determine_line_ending},
        reader::FileReader,
        search_engine::{CancelToken, SearchEngine},
    },
    types::{
        ContextConfig, ExtractionResult, FileEncoding, LineIndex, QueryResult, QueryRow,
        SearchMatch, SearchQuery, SearchResult,
    },
};

/// A single open log file: the facade over its index, reader and engines.
///
/// Holds the `LineIndex`, `FileReader`, and provides the file operations
/// (read line, search, extract context). It is built on the reader, the index
/// builder and the cache, so it lives in `infra`; it does not depend on any UI code.
pub struct LogFile {
    pub path: PathBuf,
    pub encoding: FileEncoding,
    pub index: LineIndex,
    reader: FileReader,
}

impl LogFile {
    /// Open a log file. Loads index from cache if valid; otherwise builds and saves it.
    ///
    /// - `encoding_hint`: if `None`, encoding is auto-detected.
    /// - `cache`: used to load/save the line index.
    /// - `progress`: called with bytes processed during index build (skipped when from cache).
    pub fn open(
        path: &Path,
        encoding_hint: Option<FileEncoding>,
        cache: &dyn CacheBackend,
        progress: impl FnMut(u64),
    ) -> Result<Self, LogViewError> {
        // Determine encoding
        let encoding = match encoding_hint {
            Some(e) => e,
            None => detect_encoding_from_file(path)?,
        };

        // Try cache first; discard cached index if its encoding differs from the
        // requested encoding to avoid pairing mismatched offsets with the reader.
        let index = match cache.load(path)? {
            Some(cached) if cached.encoding == encoding => cached,
            _ => {
                let idx = IndexBuilder::build(path, Some(encoding), progress)?;
                cache.save(&idx)?;
                idx
            }
        };

        let reader = FileReader::open(path, encoding)?;

        Ok(Self {
            path: path.to_owned(),
            encoding,
            index,
            reader,
        })
    }

    /// Rebuild the index unconditionally (e.g., after file change).
    pub fn rebuild_index(
        &mut self,
        cache: &dyn CacheBackend,
        progress: impl FnMut(u64),
    ) -> Result<(), LogViewError> {
        cache.invalidate(&self.path)?;
        let idx = IndexBuilder::build(&self.path, Some(self.encoding), progress)?;
        cache.save(&idx)?;
        self.adopt_index(idx)
    }

    /// Install a freshly built index and re-open the reader so its cached
    /// `file_size` matches (R-1).
    pub fn adopt_index(&mut self, index: LineIndex) -> Result<(), LogViewError> {
        self.reader = FileReader::open(&self.path, self.encoding)?;
        self.index = index;
        Ok(())
    }

    /// Splice an appended tail onto the current index and re-open the
    /// reader (R-1). Cheap: the scan only covered the appended bytes.
    pub fn adopt_tail(
        &mut self,
        cache: &dyn CacheBackend,
        tail: IndexTail,
    ) -> Result<(), LogViewError> {
        // The fingerprint cannot survive an incremental extend, so the
        // cached entry must go too — otherwise a later open would pair a
        // stale digest with a file that has moved on.
        cache.invalidate(&self.path)?;
        self.index.extend_tail(
            tail.from_offset,
            tail.new_offsets,
            tail.scanned_size,
            determine_line_ending(tail.lf_count, tail.crlf_count),
        );
        self.reader = FileReader::open(&self.path, self.encoding)?;
        Ok(())
    }

    /// How the file on disk differs from the index we hold (R-1).
    pub fn detect_change(&self) -> FileChange {
        detect_change_for(&self.path, self.index.file_size)
    }

    /// Read and decode a single line by 1-based line number.
    pub fn read_line(&self, line_number: u64) -> Result<String, LogViewError> {
        let entry = self
            .index
            .get(line_number)
            .ok_or_else(|| LogViewError::InvalidLineRange {
                start: line_number,
                end: line_number,
            })?;
        self.reader.read_line(&entry)
    }

    /// Read raw bytes for a single line by 1-based line number.
    pub fn read_line_raw(&self, line_number: u64) -> Result<Vec<u8>, LogViewError> {
        let entry = self
            .index
            .get(line_number)
            .ok_or_else(|| LogViewError::InvalidLineRange {
                start: line_number,
                end: line_number,
            })?;
        self.reader.read_raw(&entry)
    }

    /// Run a search, streaming matches via `on_match` callback.
    pub fn search(
        &self,
        query: &SearchQuery,
        cancel: &CancelToken,
        on_match: impl FnMut(&SearchMatch),
    ) -> Result<SearchResult, LogViewError> {
        SearchEngine::search(&self.index, &self.reader, query, cancel, on_match)
    }

    /// Extract context lines around the given matches.
    pub fn extract_context(
        &self,
        matches: &[SearchMatch],
        config: &ContextConfig,
        query_description: String,
    ) -> Result<ExtractionResult, LogViewError> {
        ContextExtractor::extract(
            &self.index,
            &self.reader,
            matches,
            config,
            query_description,
        )
    }

    /// Stream matches (with before/after context) straight to the export
    /// file, one line at a time — never materializing the context expansion
    /// in memory (S-10 / roadmap item 16). Returns lines written.
    pub fn export_context_streaming(
        &self,
        matches: &[SearchMatch],
        context: &ContextConfig,
        export: &crate::types::ExportConfig,
    ) -> Result<u64, LogViewError> {
        crate::infra::export_writer::ExportWriter::write_streaming(
            &self.index,
            &self.reader,
            matches,
            context,
            export,
        )
    }

    /// Execute a DSL pipeline query against this log file.
    ///
    /// The `decoder` controls how each line is parsed into typed fields —
    /// pass a `RawDecoder` for schema-less search or a `DelimitedDecoder` /
    /// `JsonlDecoder` to enable typed conditions like `level == "ERROR"`.
    pub fn execute_query(
        &self,
        dsl: &str,
        decoder: &dyn RowDecoder,
        cancel: &CancelToken,
        on_row: &mut dyn FnMut(&QueryRow),
    ) -> Result<QueryResult, LogViewError> {
        dsl_engine::execute_dsl(dsl, &self.index, &self.reader, decoder, cancel, on_row)
    }

    /// Read-only access to the underlying `FileReader` (used by contract tests
    /// and infra strategies that operate on index + reader pairs).
    pub fn reader(&self) -> &FileReader {
        &self.reader
    }

    pub fn total_lines(&self) -> u64 {
        self.index.total_lines
    }

    pub fn file_size(&self) -> u64 {
        self.index.file_size
    }
}

/// What happened to the file since the index was built (R-1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileChange {
    /// Same size — nothing to do.
    Unchanged,
    /// The file only grew: a tail scan from the last line start suffices.
    Appended { new_size: u64 },
    /// Shrunk, replaced, or unreadable — the index must be rebuilt wholesale.
    Replaced,
}

/// Compare the on-disk size against the size the index describes.
///
/// Size alone is deliberate: an append-only log grows monotonically, and a
/// rotation or truncation always makes it shrink (a brand-new file starts at
/// 0). Mtime is not consulted because a same-size rewrite is indistinguishable
/// from a touch, and the cache fingerprint already guards the cross-session
/// case with a full content hash.
pub fn detect_change_for(path: &Path, indexed_size: u64) -> FileChange {
    let Ok(meta) = std::fs::metadata(path) else {
        return FileChange::Replaced;
    };
    let size = meta.len();
    match size.cmp(&indexed_size) {
        std::cmp::Ordering::Equal => FileChange::Unchanged,
        std::cmp::Ordering::Greater => FileChange::Appended { new_size: size },
        std::cmp::Ordering::Less => FileChange::Replaced,
    }
}

/// Read enough bytes from the file to detect its encoding.
fn detect_encoding_from_file(path: &Path) -> Result<FileEncoding, LogViewError> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut buf = vec![
        0u8;
        4096.min(
            std::fs::metadata(path)
                .map(|m| m.len() as usize)
                .unwrap_or(4096)
        )
    ];
    let n = f.read(&mut buf)?;
    buf.truncate(n);
    Ok(detect_encoding(&buf))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        infra::cache::sqlite_cache::SqliteCache,
        types::{FileEncoding, SearchPattern, SearchQuery},
    };
    use std::io::Write;
    use tempfile::{NamedTempFile, TempDir};

    fn make_cache(dir: &TempDir) -> SqliteCache {
        SqliteCache::new(dir.path().join("cache.db")).unwrap()
    }

    fn make_log(content: &[u8]) -> (NamedTempFile, TempDir) {
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(content).unwrap();
        f.flush().unwrap();
        let tmp = TempDir::new().unwrap();
        (f, tmp)
    }

    #[test]
    fn open_builds_and_caches_index() {
        let (f, tmp) = make_log(b"line1\nline2\nline3\n");
        let cache = make_cache(&tmp);
        let log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
        assert_eq!(log.total_lines(), 3);
    }

    #[test]
    fn open_loads_from_cache_on_second_call() {
        let (f, tmp) = make_log(b"line1\nline2\n");
        let cache = make_cache(&tmp);
        // First open — builds index
        LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
        // Second open — should load from cache (no panic, same result)
        let log2 = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
        assert_eq!(log2.total_lines(), 2);
    }

    #[test]
    fn read_line_returns_correct_content() {
        let (f, tmp) = make_log(b"hello\nworld\n");
        let cache = make_cache(&tmp);
        let log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
        let line1 = log.read_line(1).unwrap();
        let line2 = log.read_line(2).unwrap();
        assert!(line1.contains("hello"));
        assert!(line2.contains("world"));
    }

    #[test]
    fn read_line_out_of_range_returns_error() {
        let (f, tmp) = make_log(b"only one line\n");
        let cache = make_cache(&tmp);
        let log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
        assert!(log.read_line(99).is_err());
    }

    #[test]
    fn search_finds_matches() {
        let (f, tmp) = make_log(b"ERROR: timeout\nINFO: ok\nERROR: retry\n");
        let cache = make_cache(&tmp);
        let log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();

        let query = SearchQuery {
            pattern: SearchPattern::Contains("ERROR".to_string()),
            line_range: None,
            offset_range: None,
            case_sensitive: true,
            options: Default::default(),
        };

        use crate::infra::search_engine::cancel_pair;
        let (token, _) = cancel_pair();
        let mut collected = vec![];
        let result = log
            .search(&query, &token, |m| collected.push(m.line_number()))
            .unwrap();
        assert_eq!(result.match_count, 2);
        assert_eq!(collected, vec![1, 3]);
    }

    // ── R-1: reload / tail follow ────────────────────────────────────────

    #[test]
    fn detect_change_classifies_growth_and_replacement() {
        let (mut f, tmp) = make_log(b"a\nb\n");
        let cache = make_cache(&tmp);
        let mut log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
        assert_eq!(log.detect_change(), FileChange::Unchanged);

        f.write_all(b"c\n").unwrap();
        f.flush().unwrap();
        assert!(matches!(log.detect_change(), FileChange::Appended { .. }));

        // Rotation: a fresh, shorter file at the same path.
        std::fs::write(f.path(), b"x\n").unwrap();
        assert_eq!(log.detect_change(), FileChange::Replaced);

        // …and a full rebuild recovers.
        log.rebuild_index(&cache, |_| {}).unwrap();
        assert_eq!(log.total_lines(), 1);
        assert_eq!(log.detect_change(), FileChange::Unchanged);
    }

    #[test]
    fn appending_through_the_tail_scan_matches_a_full_rebuild() {
        let (mut f, tmp) = make_log(b"line1\nline2\n");
        let cache = make_cache(&tmp);
        let mut log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
        assert_eq!(log.total_lines(), 2);

        f.write_all(b"line3\nline4\n").unwrap();
        f.flush().unwrap();

        let tail =
            IndexBuilder::scan_tail(&log.path, log.encoding, log.index.resume_offset()).unwrap();
        log.adopt_tail(&cache, tail).unwrap();

        let full = IndexBuilder::build(f.path(), Some(FileEncoding::Utf8), |_| {}).unwrap();
        assert_eq!(log.index.offsets(), full.offsets());
        assert_eq!(log.total_lines(), 4);
        assert_eq!(log.read_line(4).unwrap(), "line4\n");
    }

    /// A writer that flushes a partial line and completes it later is the
    /// normal case for `tail -f`; the previously last (incomplete) line must
    /// be re-derived rather than kept.
    #[test]
    fn tail_scan_completes_a_partially_written_last_line() {
        let (mut f, tmp) = make_log(b"line1\nlin");
        let cache = make_cache(&tmp);
        let mut log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
        assert_eq!(log.total_lines(), 2);
        assert_eq!(log.read_line(2).unwrap(), "lin");

        f.write_all(b"e2\nline3\n").unwrap();
        f.flush().unwrap();
        let tail =
            IndexBuilder::scan_tail(&log.path, log.encoding, log.index.resume_offset()).unwrap();
        log.adopt_tail(&cache, tail).unwrap();

        assert_eq!(log.total_lines(), 3);
        assert_eq!(log.read_line(2).unwrap(), "line2\n");
        assert_eq!(log.read_line(3).unwrap(), "line3\n");
        let full = IndexBuilder::build(f.path(), Some(FileEncoding::Utf8), |_| {}).unwrap();
        assert_eq!(log.index.offsets(), full.offsets());
    }

    #[test]
    fn repeated_appends_stay_consistent_with_a_full_rebuild() {
        let (mut f, tmp) = make_log(b"seed\n");
        let cache = make_cache(&tmp);
        let mut log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();
        for i in 0..20 {
            f.write_all(format!("row {i}\n").as_bytes()).unwrap();
            f.flush().unwrap();
            let tail = IndexBuilder::scan_tail(&log.path, log.encoding, log.index.resume_offset())
                .unwrap();
            log.adopt_tail(&cache, tail).unwrap();
        }
        let full = IndexBuilder::build(f.path(), Some(FileEncoding::Utf8), |_| {}).unwrap();
        assert_eq!(log.index.offsets(), full.offsets());
        assert_eq!(log.total_lines(), 21);
        assert_eq!(log.read_line(21).unwrap(), "row 19\n");
    }

    #[test]
    fn appended_lines_become_searchable_without_reopening() {
        use crate::infra::search_engine::cancel_pair;
        let (mut f, tmp) = make_log(b"INFO ok\n");
        let cache = make_cache(&tmp);
        let mut log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();

        f.write_all(b"ERROR boom\n").unwrap();
        f.flush().unwrap();
        let tail =
            IndexBuilder::scan_tail(&log.path, log.encoding, log.index.resume_offset()).unwrap();
        log.adopt_tail(&cache, tail).unwrap();

        let (token, _) = cancel_pair();
        let query = SearchQuery {
            pattern: SearchPattern::Contains("ERROR".to_string()),
            line_range: None,
            offset_range: None,
            case_sensitive: true,
            options: Default::default(),
        };
        let mut hits = vec![];
        log.search(&query, &token, |m| hits.push(m.line_number()))
            .unwrap();
        assert_eq!(hits, vec![2]);
    }

    #[test]
    fn extract_context_delegates_correctly() {
        let (f, tmp) = make_log(b"line1\nERROR\nline3\nline4\n");
        let cache = make_cache(&tmp);
        let log = LogFile::open(f.path(), Some(FileEncoding::Utf8), &cache, |_| {}).unwrap();

        use crate::infra::search_engine::cancel_pair;
        let (token, _) = cancel_pair();
        let query = SearchQuery {
            pattern: SearchPattern::Contains("ERROR".to_string()),
            line_range: None,
            offset_range: None,
            case_sensitive: true,
            options: Default::default(),
        };
        let mut collected = vec![];
        log.search(&query, &token, |m| collected.push(m.clone()))
            .unwrap();
        let extraction = log
            .extract_context(
                &collected,
                &ContextConfig {
                    before: 1,
                    after: 1,
                },
                "q".into(),
            )
            .unwrap();

        assert_eq!(extraction.total_matches, 1);
        assert_eq!(extraction.blocks[0].lines.len(), 3); // lines 1..3
    }
}
