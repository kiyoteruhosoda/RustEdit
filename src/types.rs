use crate::domain::row_handle::RowHandle;
use std::ops::RangeInclusive;
use std::path::PathBuf;

// ── Encoding ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FileEncoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    ShiftJis,
    EucJp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecoderPolicy {
    Raw,
    Delimited,
    JsonLines,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeIndexBasis {
    /// Indexes are in Rust `char` units on decoded UTF-8 text.
    Utf8CharIndex,
    /// Indexes are in decoded UTF-8 byte offsets.
    Utf8ByteIndex,
}

#[derive(Debug, Clone, Default)]
pub struct LineRenderMetadata {
    pub has_invalid_bytes: bool,
    pub non_printable_count: usize,
}

impl LineRenderMetadata {
    pub fn has_non_printable(&self) -> bool {
        self.non_printable_count > 0
    }
}

impl FileEncoding {
    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8 BOM",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
            Self::ShiftJis => "Shift_JIS / CP932",
            Self::EucJp => "EUC-JP",
        }
    }

    pub fn all() -> &'static [FileEncoding] {
        &[
            Self::Utf8,
            Self::Utf8Bom,
            Self::Utf16Le,
            Self::Utf16Be,
            Self::ShiftJis,
            Self::EucJp,
        ]
    }
}

// ── Export encoding ───────────────────────────────────────────────────────────

/// Byte encoding used when WRITING an export. Distinct from [`FileEncoding`]
/// (which describes an input log): only the handful of encodings that make
/// sense as an output target are offered, with UTF-8 BOM and CP932 present
/// for Excel interoperability (R-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum ExportEncoding {
    #[default]
    Utf8,
    Utf8Bom,
    Cp932,
}

impl ExportEncoding {
    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8 BOM",
            Self::Cp932 => "CP932 (Excel)",
        }
    }

    pub fn all() -> &'static [ExportEncoding] {
        &[Self::Utf8, Self::Utf8Bom, Self::Cp932]
    }
}

impl std::fmt::Display for ExportEncoding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

impl std::fmt::Display for FileEncoding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

// ── Line Ending ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LineEnding {
    Lf,
    CrLf,
    Mixed,
}

impl std::fmt::Display for LineEnding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Lf => write!(f, "LF"),
            Self::CrLf => write!(f, "CRLF"),
            Self::Mixed => write!(f, "Mixed"),
        }
    }
}

// ── Line Index ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LineEntry {
    pub row: RowHandle,
    pub byte_len: u32,
}

/// Snapshot of the source file's identity, captured when index construction
/// STARTS (not after it finishes). Storing post-build metadata pairs "the
/// file as it is now" with "the index as it was then" — on append-heavy logs
/// that combination validates forever while missing the appended lines (N-3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceFingerprint {
    pub file_size: u64,
    /// mtime in milliseconds since the Unix epoch.
    pub mtime_millis: i64,
    /// xxh3 over the ENTIRE byte range covered by the index. A head/tail
    /// window hash silently accepts mid-file edits of equal size (N-2).
    pub content_hash: u64,
}

#[derive(Debug, Clone)]
pub struct LineIndex {
    pub file_path: PathBuf,
    pub file_size: u64,
    pub encoding: FileEncoding,
    pub line_ending: LineEnding,
    /// Byte offset of the start of each line, strictly ascending.
    /// `offsets[0]` is the BOM width (0 when there is no BOM).
    ///
    /// This is the whole index: a line's number is its position + 1 and its
    /// byte length is the delta to the next offset (or to `file_size` for
    /// the last line). Storing full `LineEntry` values kept 32 B/line — 8 of
    /// them a constant — against the 8 B/line actually needed (§3.2 / item
    /// 10 of the roadmap: ~400 MB → ~100 MB resident for a 1 GB log).
    offsets: Vec<u64>,
    pub total_lines: u64,
    /// Present when the index was built by scanning the file (or loaded from
    /// a cache that stored it). `None` only for hand-constructed indexes.
    pub fingerprint: Option<SourceFingerprint>,
}

impl LineIndex {
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    pub fn from_offsets(
        file_path: PathBuf,
        file_size: u64,
        encoding: FileEncoding,
        line_ending: LineEnding,
        offsets: Vec<u64>,
        fingerprint: Option<SourceFingerprint>,
    ) -> Self {
        let total_lines = offsets.len() as u64;
        Self {
            file_path,
            file_size,
            encoding,
            line_ending,
            offsets,
            total_lines,
            fingerprint,
        }
    }

    pub fn len(&self) -> usize {
        self.offsets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.offsets.is_empty()
    }

    /// Raw line-start offsets (for cache serialization).
    pub fn offsets(&self) -> &[u64] {
        &self.offsets
    }

    /// Synthesize the `LineEntry` for the 0-based entry index.
    pub fn entry_at(&self, idx: usize) -> Option<LineEntry> {
        let offset = *self.offsets.get(idx)?;
        let end = self.offsets.get(idx + 1).copied().unwrap_or(self.file_size);
        Some(LineEntry {
            row: RowHandle::new(0, idx as u64 + 1, offset, 0),
            byte_len: end.saturating_sub(offset) as u32,
        })
    }

    /// Look up by 1-based line number.
    pub fn get(&self, line_number: u64) -> Option<LineEntry> {
        if line_number == 0 {
            return None;
        }
        self.entry_at((line_number - 1) as usize)
    }

    /// Iterate all entries in line order.
    pub fn iter_entries(&self) -> impl Iterator<Item = LineEntry> + '_ {
        (0..self.len()).filter_map(|i| self.entry_at(i))
    }

    /// Byte offset the last line starts at — the point a tail scan must
    /// resume from, because an append may have completed that line (R-1).
    pub fn resume_offset(&self) -> u64 {
        self.offsets.last().copied().unwrap_or(0)
    }

    /// Splice a freshly scanned tail onto this index (R-1).
    ///
    /// The previously last line is DISCARDED and re-derived from the scan:
    /// it may have been a partial write that the append has since finished.
    ///
    /// The fingerprint is cleared because it describes a file state that no
    /// longer exists and cannot be advanced without re-hashing everything.
    /// The on-disk cache entry must be invalidated alongside this call so a
    /// later session rebuilds rather than trusting a stale digest.
    pub fn extend_tail(
        &mut self,
        from_offset: u64,
        new_offsets: Vec<u64>,
        scanned_size: u64,
        line_ending: LineEnding,
    ) {
        while self.offsets.last().is_some_and(|&o| o >= from_offset) {
            self.offsets.pop();
        }
        self.offsets.extend(new_offsets);
        if self.offsets.is_empty() {
            self.offsets.push(0);
        }
        self.total_lines = self.offsets.len() as u64;
        self.file_size = scanned_size;
        self.line_ending = merge_line_ending(self.line_ending, line_ending);
        self.fingerprint = None;
    }
}

/// Combine the line ending seen so far with the one seen in an appended
/// tail. Disagreement means the file genuinely mixes both.
fn merge_line_ending(existing: LineEnding, appended: LineEnding) -> LineEnding {
    if existing == appended {
        existing
    } else {
        LineEnding::Mixed
    }
}

// ── Search ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub enum SearchPattern {
    Contains(String),
    Regex(String),
}

/// Modifiers that change what "matches" means for a pattern (R-8).
///
/// `whole_word` restricts a literal to word boundaries so `err` stops
/// hitting `error`; `invert` selects the lines that DON'T match, which is
/// the only way to express "everything except heartbeats" — the regex
/// engine has no lookaround to spell it as a pattern.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MatchOptions {
    pub whole_word: bool,
    pub invert: bool,
}

impl MatchOptions {
    pub fn is_plain(self) -> bool {
        self == Self::default()
    }

    /// Short human-readable suffix for filter labels ("" when plain).
    pub fn label_suffix(self) -> &'static str {
        match (self.whole_word, self.invert) {
            (false, false) => "",
            (true, false) => " [word]",
            (false, true) => " [NOT]",
            (true, true) => " [word, NOT]",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SearchQuery {
    pub pattern: SearchPattern,
    pub line_range: Option<RangeInclusive<u64>>,
    pub offset_range: Option<RangeInclusive<u64>>,
    pub case_sensitive: bool,
    pub options: MatchOptions,
}

#[derive(Debug, Clone)]
pub struct SearchMatch {
    pub line_number: u64,
    pub byte_offset: u64,
    pub row: RowHandle,
    pub byte_len: u32,
    pub line_content: String,
    /// Byte spans within `line_content` where the pattern matched.
    pub match_spans: Vec<(usize, usize)>,
}

#[derive(Debug)]
pub struct SearchResult {
    /// Number of matches streamed through `on_match`. The engine no longer
    /// accumulates the matches itself — the UI already keeps the only copy,
    /// and holding a second one doubled resident memory on large result
    /// sets (S-1 / roadmap item 12).
    pub match_count: u64,
    pub scanned_lines: u64,
    pub cancelled: bool,
    /// True when the scan stopped early because the match cap was reached.
    pub truncated: bool,
}

// ── Context Extraction ────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct ContextConfig {
    pub before: u64,
    pub after: u64,
}

#[derive(Debug, Clone)]
pub struct ContextLine {
    pub row: RowHandle,
    pub byte_len: u32,
    pub content: String,
    pub is_match: bool,
    pub match_spans: Vec<(usize, usize)>,
}

#[derive(Debug, Clone)]
pub struct ContextBlock {
    pub start_line: u64,
    pub end_line: u64,
    pub lines: Vec<ContextLine>,
}

#[derive(Debug, Clone)]
pub struct ExtractionResult {
    pub source_file: PathBuf,
    pub query_description: String,
    pub context: ContextConfig,
    pub blocks: Vec<ContextBlock>,
    pub total_matches: u64,
}

// ── Query ────────────────────────────────────────────────────────────────────

pub use crate::domain::query::TypedValue;

/// Compatibility alias for legacy call sites.
pub type QueryValue = TypedValue;

#[derive(Debug, Clone)]
pub struct QueryRow {
    pub line_number: u64,
    pub byte_offset: u64,
    pub row: RowHandle,
    pub byte_len: u32,
    pub render_metadata: LineRenderMetadata,
    /// Ordered column names for this row (matches `values` index-for-index).
    pub columns: Vec<String>,
    pub values: Vec<QueryValue>,
}

impl QueryRow {
    pub fn get(&self, col: &str) -> Option<&QueryValue> {
        self.columns
            .iter()
            .position(|c| c == col)
            .map(|i| &self.values[i])
    }
}

#[derive(Debug, Clone)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<QueryRow>,
    pub scanned: u64,
    pub cancelled: bool,
}

// ── Export ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    PlainText,
    Csv,
    Tsv,
    JsonLines,
    Project,
}

impl ExportFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::PlainText => "Plain Text",
            Self::Csv => "CSV",
            Self::Tsv => "TSV",
            Self::JsonLines => "JSON Lines",
            Self::Project => "Project",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::PlainText => "txt",
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::JsonLines => "jsonl",
            Self::Project => "rlvp",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExportConfig {
    pub format: ExportFormat,
    pub output_path: PathBuf,
    pub include_byte_offset: bool,
    pub include_line_number: bool,
    /// Byte encoding of the produced file (R-6).
    pub encoding: ExportEncoding,
}

impl SearchMatch {
    pub fn line_number(&self) -> u64 {
        self.row.line_no
    }
    pub fn byte_offset(&self) -> u64 {
        self.row.offset
    }
}

impl ContextLine {
    pub fn line_number(&self) -> u64 {
        self.row.line_no
    }
    pub fn byte_offset(&self) -> u64 {
        self.row.offset
    }
}

impl QueryRow {
    pub fn line_number(&self) -> u64 {
        self.row.line_no
    }
    pub fn byte_offset(&self) -> u64 {
        self.row.offset
    }
}

impl LineEntry {
    pub fn line_number(&self) -> u64 {
        self.row.line_no
    }
    pub fn byte_offset(&self) -> u64 {
        self.row.offset
    }
}
