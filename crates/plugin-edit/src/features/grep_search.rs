//! The part of Find in files that runs off the UI thread: walk a folder,
//! pick the files the filters let through, and search them line by line.
//!
//! Lines are counted the way the editor counts them (every line break
//! [`Document`] knows), so a result opens on the line it names. Files are
//! decoded as opening them would ([`encoding::decode`]): UTF-8, UTF-16 with
//! a BOM, Shift_JIS and EUC-JP all search the same.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use edicore_text::{Document, LogicalLine};
use regex::Regex;

use crate::encoding::{self, TextEncoding};

/// A line longer than this keeps only a piece around its first match.
const SNIPPET_BYTES: usize = 400;
/// Room kept before the first match in such a piece.
const SNIPPET_LEAD: usize = 80;
/// Bytes looked at for a NUL, to tell a binary file.
const BINARY_PROBE: usize = 8 * 1024;
/// How often the walk reports how far it got.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// A file name pattern: `*` stands for any run of characters, `?` for one.
/// Case does not matter, as on Windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamePattern(Vec<char>);

impl NamePattern {
    pub fn new(glob: &str) -> Self {
        Self(glob.to_lowercase().chars().collect())
    }

    pub fn matches(&self, name: &str) -> bool {
        let name: Vec<char> = name.to_lowercase().chars().collect();
        let pat = &self.0;
        let (mut p, mut n) = (0, 0);
        // Where the last `*` was, and where in the name it stood then.
        let mut star: Option<(usize, usize)> = None;
        while n < name.len() {
            if p < pat.len() && (pat[p] == '?' || pat[p] == name[n]) {
                p += 1;
                n += 1;
            } else if p < pat.len() && pat[p] == '*' {
                star = Some((p, n));
                p += 1;
            } else if let Some((sp, sn)) = star {
                p = sp + 1;
                n = sn + 1;
                star = Some((sp, sn + 1));
            } else {
                return false;
            }
        }
        pat[p..].iter().all(|&c| c == '*')
    }
}

/// The words of a filter box: split at `;`, `,`, spaces and line breaks.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split([';', ',', ' ', '\t', '\n', '\r'])
        .map(str::trim)
        .filter(|w| !w.is_empty())
}

/// "Files to include": `*.rs`, `.rs` and `rs` all mean files ending in
/// `.rs`; a word with a wildcard or a dot inside is a name pattern
/// (`Cargo.*`, `README.md`). Empty means every file.
pub fn parse_include(text: &str) -> Vec<NamePattern> {
    words(text)
        .map(|w| {
            if w.contains(['*', '?']) {
                NamePattern::new(w)
            } else if let Some(ext) = w.strip_prefix('.') {
                NamePattern::new(&format!("*.{ext}"))
            } else if w.contains('.') {
                NamePattern::new(w)
            } else {
                NamePattern::new(&format!("*.{w}"))
            }
        })
        .collect()
}

/// "Files and folders to exclude": name patterns, matched against each
/// file's and folder's own name (`target`, `*.min.js`, `.git`).
pub fn parse_exclude(text: &str) -> Vec<NamePattern> {
    words(text).map(NamePattern::new).collect()
}

/// What to search, and where.
#[derive(Clone, Debug)]
pub struct GrepQuery {
    pub pattern: Regex,
    /// The pattern is plain text (maybe whole words), not a regular
    /// expression: a file whose text does not hold it at all is passed over
    /// without splitting it into lines.
    pub literal: bool,
    pub root: PathBuf,
    /// Look in folders below `root`, not only in `root` itself.
    pub subfolders: bool,
    /// With `subfolders`: how many levels below `root`. `None` for all.
    pub max_depth: Option<usize>,
    /// Empty for every file.
    pub include: Vec<NamePattern>,
    pub exclude: Vec<NamePattern>,
    /// Leave out names starting with a dot, and on Windows files and
    /// folders marked hidden.
    pub skip_hidden: bool,
    /// Larger files are counted and left out.
    pub max_file_bytes: u64,
    /// Stop once this many matching lines are found.
    pub max_lines: usize,
}

/// One matching line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineHit {
    /// From 0.
    pub line: u32,
    /// The line's text, or a piece of it when it is long.
    pub text: String,
    /// Where in the whole line `text` starts, in bytes. Not 0 when a long
    /// line was cut to a piece.
    pub offset: usize,
    /// The matches, in bytes of the whole line.
    pub ranges: Vec<Range<usize>>,
    /// Where the first match starts, in characters from 1.
    pub column: usize,
}

impl LineHit {
    /// The matches as byte ranges of `text`, cut to what it holds.
    pub fn ranges_in_text(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        let end = self.offset + self.text.len();
        self.ranges.iter().filter_map(move |r| {
            let s = r.start.clamp(self.offset, end) - self.offset;
            let e = r.end.clamp(self.offset, end) - self.offset;
            (s < e).then_some(s..e)
        })
    }
}

/// The matching lines of one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileHits {
    pub path: PathBuf,
    pub encoding: TextEncoding,
    pub lines: Vec<LineHit>,
}

impl FileHits {
    pub fn match_count(&self) -> usize {
        self.lines.iter().map(|l| l.ranges.len()).sum()
    }
}

/// How far a search got.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Files read and searched.
    pub searched: usize,
    pub matched_files: usize,
    pub matched_lines: usize,
    pub matches: usize,
    pub skipped_binary: usize,
    pub skipped_large: usize,
    /// Files or folders that could not be read.
    pub unreadable: usize,
}

/// What the search sends back while it runs.
#[derive(Debug)]
pub enum GrepMessage {
    Found(FileHits),
    /// Now and then: the counts so far and the folder being read.
    Progress(Counts, PathBuf),
    /// The last message.
    Done {
        counts: Counts,
        /// Stopped at [`GrepQuery::max_lines`].
        truncated: bool,
        cancelled: bool,
    },
}

/// Run a search to the end, sending what it finds to `out`. Stops early
/// when `cancel` is set or `out` is gone.
pub fn run(query: &GrepQuery, cancel: &Arc<AtomicBool>, out: &Sender<GrepMessage>) {
    let mut walk = Walk {
        query,
        cancel,
        out,
        counts: Counts::default(),
        truncated: false,
        last_progress: Instant::now(),
    };
    let stopped = !walk.folder(&query.root, 0);
    let cancelled = stopped && !walk.truncated;
    let _ = out.send(GrepMessage::Done {
        counts: walk.counts,
        truncated: walk.truncated,
        cancelled,
    });
}

/// The matching lines of one file's text, at most `room` of them, and
/// whether there were more.
pub fn search_text(text: &str, query: &GrepQuery, room: usize) -> (Vec<LineHit>, bool) {
    let mut lines = Vec::new();
    if query.literal && !query.pattern.is_match(text) {
        return (lines, false);
    }
    let doc = Document::from_text(text);
    for index in 0..doc.line_count() {
        let line: String = doc.line(LogicalLine(index)).into();
        let body = line.trim_end_matches(['\r', '\n']);
        let ranges: Vec<Range<usize>> = query
            .pattern
            .find_iter(body)
            .filter(|m| !m.is_empty())
            .map(|m| m.range())
            .collect();
        if ranges.is_empty() {
            continue;
        }
        if lines.len() == room {
            return (lines, true);
        }
        let (text, offset) = snippet(body, ranges[0].start);
        let column = body[..ranges[0].start].chars().count() + 1;
        lines.push(LineHit {
            line: index,
            text,
            offset,
            ranges,
            column,
        });
    }
    (lines, false)
}

/// The line, or a piece of a long one around `at`, and where it starts.
fn snippet(body: &str, at: usize) -> (String, usize) {
    if body.len() <= SNIPPET_BYTES {
        return (body.to_string(), 0);
    }
    let mut start = at.saturating_sub(SNIPPET_LEAD);
    while !body.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (start + SNIPPET_BYTES).min(body.len());
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    (body[start..end].to_string(), start)
}

/// Whether the bytes look like a binary file rather than text: a NUL near
/// the start, unless a BOM says it is UTF-16 (which is full of them).
pub fn looks_binary(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        return false;
    }
    bytes[..bytes.len().min(BINARY_PROBE)].contains(&0)
}

struct Walk<'a> {
    query: &'a GrepQuery,
    cancel: &'a Arc<AtomicBool>,
    out: &'a Sender<GrepMessage>,
    counts: Counts,
    truncated: bool,
    last_progress: Instant,
}

impl Walk<'_> {
    /// Search `dir`, `depth` levels below the root. `false` to stop.
    fn folder(&mut self, dir: &Path, depth: usize) -> bool {
        if self.last_progress.elapsed() >= PROGRESS_EVERY {
            self.last_progress = Instant::now();
            if self
                .out
                .send(GrepMessage::Progress(
                    self.counts.clone(),
                    dir.to_path_buf(),
                ))
                .is_err()
            {
                return false;
            }
        }
        let Ok(read) = std::fs::read_dir(dir) else {
            self.counts.unreadable += 1;
            return true;
        };
        let mut files = Vec::new();
        let mut folders = Vec::new();
        for entry in read.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().to_string();
            if self.query.exclude.iter().any(|p| p.matches(&name)) {
                continue;
            }
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            // A link is followed to a file, but not into a folder: a link
            // back up would never end.
            let (is_dir, is_file) = if kind.is_symlink() {
                let meta = std::fs::metadata(&path);
                (false, meta.is_ok_and(|m| m.is_file()))
            } else {
                (kind.is_dir(), kind.is_file())
            };
            if self.query.skip_hidden && is_hidden(&name, &entry) {
                continue;
            }
            if is_dir {
                folders.push((name, path));
            } else if is_file {
                files.push((name, path));
            }
        }
        let by_name = |a: &(String, PathBuf), b: &(String, PathBuf)| {
            a.0.to_lowercase()
                .cmp(&b.0.to_lowercase())
                .then_with(|| a.0.cmp(&b.0))
        };
        files.sort_by(by_name);
        folders.sort_by(by_name);
        for (name, path) in files {
            if self.cancel.load(Ordering::Relaxed) {
                return false;
            }
            let included = self.query.include.is_empty()
                || self.query.include.iter().any(|p| p.matches(&name));
            if included && !self.file(&path) {
                return false;
            }
        }
        let deeper = self.query.subfolders && self.query.max_depth.is_none_or(|max| depth < max);
        if deeper {
            for (_, path) in folders {
                if !self.folder(&path, depth + 1) {
                    return false;
                }
            }
        }
        true
    }

    /// Search one file. `false` to stop.
    fn file(&mut self, path: &Path) -> bool {
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if size > self.query.max_file_bytes {
            self.counts.skipped_large += 1;
            return true;
        }
        let Ok(bytes) = std::fs::read(path) else {
            self.counts.unreadable += 1;
            return true;
        };
        if looks_binary(&bytes) {
            self.counts.skipped_binary += 1;
            return true;
        }
        self.counts.searched += 1;
        let decoded = encoding::decode(&bytes);
        let room = self.query.max_lines - self.counts.matched_lines;
        let (lines, full) = search_text(&decoded.text, self.query, room);
        if !lines.is_empty() {
            let hits = FileHits {
                path: path.to_path_buf(),
                encoding: decoded.encoding,
                lines,
            };
            self.counts.matched_files += 1;
            self.counts.matched_lines += hits.lines.len();
            self.counts.matches += hits.match_count();
            if self.out.send(GrepMessage::Found(hits)).is_err() {
                return false;
            }
        }
        if full || self.counts.matched_lines >= self.query.max_lines {
            self.truncated = true;
            return false;
        }
        true
    }
}

#[cfg(windows)]
fn is_hidden(name: &str, entry: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    name.starts_with('.')
        || entry
            .metadata()
            .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0)
}

#[cfg(not(windows))]
fn is_hidden(name: &str, _entry: &std::fs::DirEntry) -> bool {
    name.starts_with('.')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::find::{FindOptions, build_pattern};
    use std::sync::mpsc;

    fn query(root: &Path, text: &str) -> GrepQuery {
        GrepQuery {
            pattern: build_pattern(text, FindOptions::default()).unwrap(),
            literal: true,
            root: root.to_path_buf(),
            subfolders: true,
            max_depth: None,
            include: Vec::new(),
            exclude: parse_exclude(".git; target"),
            skip_hidden: true,
            max_file_bytes: 10 * 1024 * 1024,
            max_lines: 10_000,
        }
    }

    /// The files found, as paths under the root with `/`, and the end.
    fn search(q: &GrepQuery) -> (Vec<FileHits>, Counts, bool) {
        let (tx, rx) = mpsc::channel();
        run(q, &Arc::new(AtomicBool::new(false)), &tx);
        let mut found = Vec::new();
        for message in rx {
            match message {
                GrepMessage::Found(hits) => found.push(hits),
                GrepMessage::Progress(..) => {}
                GrepMessage::Done {
                    counts, truncated, ..
                } => return (found, counts, truncated),
            }
        }
        unreachable!("the search always says it is done")
    }

    fn names(root: &Path, found: &[FileHits]) -> Vec<String> {
        found
            .iter()
            .map(|f| {
                f.path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect()
    }

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write = |p: &str, text: &[u8]| {
            let path = root.join(p);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("a.txt", b"needle here\nnothing\nNEEDLE again\n");
        write("b.rs", b"fn needle() {}\n");
        write("notes/c.md", b"# needle\n");
        write("notes/deep/d.txt", b"needle deep\n");
        write("target/e.txt", b"needle in target\n");
        write(".hidden/f.txt", b"needle hidden\n");
        write(".g.txt", b"needle dot file\n");
        write("bin.dat", b"needle\0\x01\x02");
        dir
    }

    #[test]
    fn name_patterns_take_stars_and_question_marks_and_ignore_case() {
        let p = NamePattern::new("*.rs");
        assert!(p.matches("main.rs"));
        assert!(p.matches("MAIN.RS"));
        assert!(!p.matches("main.rsx"));
        assert!(NamePattern::new("a?c*.t*t").matches("abcdef.txt"));
        assert!(NamePattern::new("*").matches(""));
        assert!(NamePattern::new("target").matches("Target"));
        assert!(!NamePattern::new("target").matches("targets"));
        assert!(NamePattern::new("*a*b").matches("xxaxxab"));
    }

    #[test]
    fn include_words_can_be_extensions_or_names() {
        let include = parse_include("*.rs; .md, txt  Cargo.*");
        let ok = |name: &str| include.iter().any(|p| p.matches(name));
        assert!(ok("x.rs"));
        assert!(ok("x.md"));
        assert!(ok("x.txt"));
        assert!(ok("Cargo.toml"));
        assert!(!ok("x.log"));
        assert!(!ok("txt"));
        assert!(parse_include("  ").is_empty());
    }

    #[test]
    fn subfolders_are_searched_and_excluded_hidden_and_binary_ones_are_not() {
        let dir = tree();
        let root = dir.path();
        let (found, counts, truncated) = search(&query(root, "needle"));
        assert_eq!(
            names(root, &found),
            ["a.txt", "b.rs", "notes/c.md", "notes/deep/d.txt"]
        );
        assert!(!truncated);
        assert_eq!(counts.skipped_binary, 1);
        assert_eq!(counts.matched_files, 4);
        // Case does not matter by default: both lines of a.txt.
        assert_eq!(found[0].lines.len(), 2);
        assert_eq!(found[0].lines[1].line, 2);
        assert_eq!(found[0].lines[1].ranges.len(), 1);
        assert_eq!(found[0].lines[1].ranges[0], 0..6);
        assert_eq!(counts.matches, 5);
    }

    #[test]
    fn only_the_folder_itself_or_a_few_levels_down() {
        let dir = tree();
        let root = dir.path();
        let mut q = query(root, "needle");
        q.subfolders = false;
        assert_eq!(names(root, &search(&q).0), ["a.txt", "b.rs"]);
        q.subfolders = true;
        q.max_depth = Some(1);
        assert_eq!(names(root, &search(&q).0), ["a.txt", "b.rs", "notes/c.md"]);
    }

    #[test]
    fn filters_pick_the_files() {
        let dir = tree();
        let root = dir.path();
        let mut q = query(root, "needle");
        q.include = parse_include("txt");
        assert_eq!(names(root, &search(&q).0), ["a.txt", "notes/deep/d.txt"]);
        q.include = Vec::new();
        q.exclude = parse_exclude("notes *.rs");
        assert_eq!(names(root, &search(&q).0), ["a.txt", "target/e.txt"]);
        q.exclude = Vec::new();
        q.skip_hidden = false;
        let all = names(root, &search(&q).0);
        assert!(all.contains(&".g.txt".to_string()));
        assert!(all.contains(&".hidden/f.txt".to_string()));
    }

    #[test]
    fn large_files_are_left_out_and_the_search_stops_at_the_limit() {
        let dir = tree();
        let root = dir.path();
        let mut q = query(root, "needle");
        q.max_file_bytes = 12;
        let (found, counts, _) = search(&q);
        assert_eq!(names(root, &found), ["notes/c.md", "notes/deep/d.txt"]);
        assert!(counts.skipped_large >= 2);

        let mut q = query(root, "needle");
        q.max_lines = 3;
        let (found, counts, truncated) = search(&q);
        assert!(truncated);
        assert_eq!(counts.matched_lines, 3);
        assert_eq!(names(root, &found), ["a.txt", "b.rs"]);
    }

    #[test]
    fn regular_expressions_and_japanese_encodings_search_like_the_editor() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // "検索" in Shift_JIS, on the second line.
        let text = "これは日本語の文章です。\n検索する行です。ここにもう少し文字を書いておきます。\n終わりの行です。\n";
        let (sjis, _, _) = encoding_rs::SHIFT_JIS.encode(text);
        std::fs::write(root.join("sjis.txt"), &sjis).unwrap();
        std::fs::write(root.join("crlf.txt"), "x\r\nkey=1\r\n").unwrap();
        let mut q = query(root, "検索");
        let (found, _, _) = search(&q);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].encoding, TextEncoding::ShiftJis);
        assert_eq!(found[0].lines[0].line, 1);
        assert_eq!(
            found[0].lines[0].text,
            "検索する行です。ここにもう少し文字を書いておきます。"
        );

        q.pattern = build_pattern(
            r"^key=\d$",
            FindOptions {
                regex: true,
                ..FindOptions::default()
            },
        )
        .unwrap();
        q.literal = false;
        let (found, _, _) = search(&q);
        assert_eq!(names(root, &found), ["crlf.txt"]);
        assert_eq!(found[0].lines[0].line, 1);
    }

    #[test]
    fn a_long_line_keeps_a_piece_around_its_first_match() {
        let line = format!("{}needle{}", "a".repeat(1000), "b".repeat(1000));
        let q = query(Path::new("."), "needle");
        let (lines, _) = search_text(&line, &q, 10);
        let hit = &lines[0];
        assert_eq!(hit.ranges.len(), 1);
        assert_eq!(hit.ranges[0], 1000..1006);
        assert_eq!(hit.column, 1001);
        assert!(hit.text.len() <= SNIPPET_BYTES);
        assert_eq!(hit.offset, 1000 - SNIPPET_LEAD);
        let shown: Vec<_> = hit.ranges_in_text().collect();
        assert_eq!(&hit.text[shown[0].clone()], "needle");
    }

    #[test]
    fn a_cancelled_search_says_so() {
        let dir = tree();
        let (tx, rx) = mpsc::channel();
        run(
            &query(dir.path(), "needle"),
            &Arc::new(AtomicBool::new(true)),
            &tx,
        );
        // Let go of the sender, or reading to the end would wait forever.
        drop(tx);
        let last = rx.into_iter().last().unwrap();
        assert!(matches!(
            last,
            GrepMessage::Done {
                cancelled: true,
                ..
            }
        ));
    }

    #[test]
    fn utf16_with_a_bom_is_text_and_nul_bytes_are_binary() {
        assert!(!looks_binary(&[0xFF, 0xFE, b'a', 0]));
        assert!(looks_binary(b"ab\0cd"));
        assert!(!looks_binary("日本語".as_bytes()));
    }
}
