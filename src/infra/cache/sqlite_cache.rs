use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use xxhash_rust::xxh3::Xxh3;

use crate::{
    error::LogViewError,
    types::{FileEncoding, LineEnding, LineIndex, SourceFingerprint},
};

use super::CacheBackend;

/// Bump when the stored data semantics change. Older databases are wiped
/// wholesale; they only ever held rebuildable cache data.
///
/// - v2: `xxhash` became a full-file xxh3 captured at index-build start
///   (previously a head/tail 4 MB window hash taken at save time — N-2/N-3).
/// - v3: `line_index` (one row per line, ~34 B/line, ~15 s to save a 1 GB
///   log) replaced by `line_offsets` — one delta+varint BLOB per file,
///   ~1–2 B/line, saved and loaded in milliseconds (roadmap item 11).
const SCHEMA_VERSION: i32 = 3;

pub struct SqliteCache {
    db_path: PathBuf,
}

impl SqliteCache {
    pub fn new(db_path: PathBuf) -> Result<Self, LogViewError> {
        // One initialisation at a time: each open log builds its cache on its
        // own thread, and switching the journal mode or creating the schema
        // needs the whole database. Two at once got "database is locked".
        static INIT: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _init = INIT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let conn = open_conn(&db_path)?;
        // Stored in the database file, so once is enough; doing it on every
        // open took an exclusive lock each time.
        conn.execute_batch("PRAGMA journal_mode=WAL;")?;
        create_schema(&conn)?;
        Ok(Self { db_path })
    }

    fn open(&self) -> Result<Connection, LogViewError> {
        open_conn(&self.db_path)
    }
}

fn open_conn(path: &Path) -> Result<Connection, LogViewError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let conn = Connection::open(path)?;
    // Every open log indexes on its own thread, and a session restore starts
    // several at once. Without a wait, the second to touch the database gets
    // SQLITE_BUSY ("database is locked") and its file never finishes opening.
    conn.busy_timeout(std::time::Duration::from_secs(10))?;
    // foreign_keys is rusqlite's default today, but ON DELETE CASCADE
    // correctness must not hinge on a dependency's default — set it
    // explicitly (review §3.1).
    conn.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;")?;
    Ok(conn)
}

fn create_schema(conn: &Connection) -> Result<(), LogViewError> {
    let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version != SCHEMA_VERSION {
        // Older versions stored differently-shaped data; keeping those rows
        // would let stale indexes pass the new validation. Cache data is
        // always rebuildable — drop everything.
        conn.execute_batch(
            "DROP TABLE IF EXISTS line_index;
             DROP TABLE IF EXISTS line_offsets;
             DROP TABLE IF EXISTS file_metadata;",
        )?;
        conn.execute_batch(&format!("PRAGMA user_version={SCHEMA_VERSION};"))?;
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS file_metadata (
            id            INTEGER PRIMARY KEY,
            file_path     TEXT    NOT NULL UNIQUE,
            file_size     INTEGER NOT NULL,
            last_modified INTEGER NOT NULL,
            xxhash        INTEGER NOT NULL,
            encoding      TEXT    NOT NULL,
            line_ending   TEXT    NOT NULL,
            total_lines   INTEGER NOT NULL,
            created_at    INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS line_offsets (
            file_id INTEGER PRIMARY KEY REFERENCES file_metadata(id) ON DELETE CASCADE,
            data    BLOB NOT NULL
        );",
    )?;
    Ok(())
}

// ── Offset BLOB codec ────────────────────────────────────────────────────────
//
// Line-start offsets are a strictly ascending u64 sequence; storing them as
// one RDB row per line cost ~34 B/line and a full transaction per line
// (§3.1/§3.3). Delta + LEB128 varint encoding stores typical 80-byte log
// lines in a single byte each.

fn encode_offsets(offsets: &[u64]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(offsets.len() * 2);
    let mut prev = 0u64;
    for &off in offsets {
        write_varint(&mut buf, off - prev);
        prev = off;
    }
    buf
}

/// Decode; returns `None` when the blob is malformed or the count doesn't
/// match `expected` (treated as a corrupt cache entry by the caller).
fn decode_offsets(data: &[u8], expected: usize) -> Option<Vec<u64>> {
    // `expected` comes from the DB's total_lines column — untrusted. Every
    // varint needs at least one byte, so data.len() bounds the real count;
    // pre-allocating the raw value would let a corrupt row (e.g. -1 read as
    // ~1.8e19) panic Vec::with_capacity instead of falling to a cache miss.
    let mut out: Vec<u64> = Vec::with_capacity(expected.min(data.len()));
    let mut pos = 0usize;
    let mut prev = 0u64;
    while pos < data.len() {
        let (delta, used) = read_varint(&data[pos..])?;
        pos += used;
        let off = prev.checked_add(delta)?;
        out.push(off);
        prev = off;
    }
    (out.len() == expected).then_some(out)
}

fn write_varint(buf: &mut Vec<u8>, mut v: u64) {
    loop {
        let byte = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            buf.push(byte);
            return;
        }
        buf.push(byte | 0x80);
    }
}

/// Returns (value, bytes consumed), or `None` on truncated/overlong input.
fn read_varint(data: &[u8]) -> Option<(u64, usize)> {
    let mut v: u64 = 0;
    for (i, &byte) in data.iter().enumerate().take(10) {
        let part = u64::from(byte & 0x7F);
        if i == 9 && part > 1 {
            return None; // would overflow u64
        }
        v |= part << (7 * i);
        if byte & 0x80 == 0 {
            return Some((v, i + 1));
        }
    }
    None
}

impl CacheBackend for SqliteCache {
    fn save(&self, index: &LineIndex) -> Result<(), LogViewError> {
        let conn = self.open()?;

        // Persist the fingerprint captured when the build STARTED. Re-statting
        // the file here would pair a post-build mtime/hash with pre-build
        // entries — on a growing log the stale index would then validate on
        // every future open (N-3).
        let SourceFingerprint {
            file_size,
            mtime_millis: mtime,
            content_hash: hash,
        } = match index.fingerprint {
            Some(fp) => fp,
            None => SourceFingerprint {
                file_size: index.file_size,
                mtime_millis: mtime_millis(&index.file_path)?,
                content_hash: compute_full_hash(&index.file_path)?,
            },
        };
        let encoding_str = encoding_to_str(index.encoding);
        let ending_str = line_ending_to_str(index.line_ending);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let path_str = index.file_path.to_string_lossy().to_string();

        // Delete + insert + blob insert must be atomic: with foreign_keys ON,
        // a concurrent save/invalidate for the same path could cascade-delete
        // the metadata row between our statements and fail the blob insert
        // (or pair our blob with someone else's metadata).
        let tx = conn.unchecked_transaction()?;

        // Remove stale entry if present
        tx.execute(
            "DELETE FROM file_metadata WHERE file_path = ?1",
            params![path_str],
        )?;

        tx.execute(
            "INSERT INTO file_metadata
                (file_path, file_size, last_modified, xxhash, encoding, line_ending, total_lines, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                path_str,
                file_size as i64,
                mtime,
                hash as i64,
                encoding_str,
                ending_str,
                index.total_lines as i64,
                now,
            ],
        )?;

        let file_id: i64 = tx.query_row(
            "SELECT id FROM file_metadata WHERE file_path = ?1",
            params![path_str],
            |r| r.get(0),
        )?;

        // One delta+varint BLOB for the whole file (item 11) — a single
        // insert instead of one row per line.
        let blob = encode_offsets(index.offsets());
        tx.execute(
            "INSERT INTO line_offsets (file_id, data) VALUES (?1, ?2)",
            params![file_id, blob],
        )?;

        tx.commit()?;
        Ok(())
    }

    fn load(&self, path: &Path) -> Result<Option<LineIndex>, LogViewError> {
        let conn = self.open()?;
        let path_str = path.to_string_lossy().to_string();

        let meta = conn
            .query_row(
                "SELECT id, file_size, last_modified, xxhash, encoding, line_ending, total_lines
                 FROM file_metadata WHERE file_path = ?1",
                params![path_str],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)? as u64,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)? as u64,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, i64>(6)? as u64,
                    ))
                },
            )
            .optional()?;

        let (file_id, cached_size, cached_mtime, cached_hash, enc_str, ending_str, total_lines) =
            match meta {
                None => return Ok(None),
                Some(m) => m,
            };

        // Validate against current file state. A size change always
        // invalidates (offsets past the change are meaningless); with equal
        // sizes, an mtime match is the trusted fast path and an mtime
        // mismatch falls back to comparing the FULL-file hash — a head/tail
        // window hash silently accepted same-size mid-file edits (N-2).
        let current_size = match std::fs::metadata(path) {
            Ok(m) => m.len(),
            Err(_) => return Ok(None),
        };
        if current_size != cached_size {
            self.invalidate(path)?;
            return Ok(None);
        }
        let current_mtime = mtime_millis(path).unwrap_or(0);
        if current_mtime != cached_mtime {
            let current_hash = compute_full_hash(path)?;
            if current_hash != cached_hash {
                // Cache is stale — caller should rebuild
                self.invalidate(path)?;
                return Ok(None);
            }
            // Content unchanged (touch / copy / restore reset the mtime).
            // Repair the stored mtime so the NEXT open takes the fast path —
            // otherwise every future open of this file re-hashes it in full.
            let _ = conn.execute(
                "UPDATE file_metadata SET last_modified = ?1 WHERE id = ?2",
                params![current_mtime, file_id],
            );
        }

        // Load the offset blob
        let blob: Option<Vec<u8>> = conn
            .query_row(
                "SELECT data FROM line_offsets WHERE file_id = ?1",
                params![file_id],
                |r| r.get(0),
            )
            .optional()?;
        let offsets = blob.and_then(|data| decode_offsets(&data, total_lines as usize));
        let Some(offsets) = offsets else {
            // Missing or corrupt blob — treat as a cache miss.
            self.invalidate(path)?;
            return Ok(None);
        };

        let encoding = str_to_encoding(&enc_str);
        let line_ending = str_to_line_ending(&ending_str);

        Ok(Some(LineIndex::from_offsets(
            path.to_owned(),
            cached_size,
            encoding,
            line_ending,
            offsets,
            Some(SourceFingerprint {
                file_size: cached_size,
                mtime_millis: cached_mtime,
                content_hash: cached_hash,
            }),
        )))
    }

    fn invalidate(&self, path: &Path) -> Result<(), LogViewError> {
        let conn = self.open()?;
        let path_str = path.to_string_lossy().to_string();
        conn.execute(
            "DELETE FROM file_metadata WHERE file_path = ?1",
            params![path_str],
        )?;
        Ok(())
    }
}

fn mtime_millis(path: &Path) -> Result<i64, LogViewError> {
    let mtime = std::fs::metadata(path)?
        .modified()
        .unwrap_or(UNIX_EPOCH)
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    Ok(mtime)
}

/// Compute the streaming xxh3 of the ENTIRE file — the same digest the
/// index builder produces while scanning. Only runs on the slow path
/// (size equal but mtime changed), where a full read is still much cheaper
/// than rebuilding the index.
fn compute_full_hash(path: &Path) -> Result<u64, LogViewError> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Xxh3::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.digest())
}

fn encoding_to_str(enc: FileEncoding) -> &'static str {
    match enc {
        FileEncoding::Utf8 => "utf8",
        FileEncoding::Utf8Bom => "utf8bom",
        FileEncoding::Utf16Le => "utf16le",
        FileEncoding::Utf16Be => "utf16be",
        FileEncoding::ShiftJis => "shiftjis",
        FileEncoding::EucJp => "eucjp",
    }
}

fn str_to_encoding(s: &str) -> FileEncoding {
    match s {
        "utf8bom" => FileEncoding::Utf8Bom,
        "utf16le" => FileEncoding::Utf16Le,
        "utf16be" => FileEncoding::Utf16Be,
        "shiftjis" => FileEncoding::ShiftJis,
        "eucjp" => FileEncoding::EucJp,
        _ => FileEncoding::Utf8,
    }
}

fn line_ending_to_str(e: LineEnding) -> &'static str {
    match e {
        LineEnding::Lf => "lf",
        LineEnding::CrLf => "crlf",
        LineEnding::Mixed => "mixed",
    }
}

fn str_to_line_ending(s: &str) -> LineEnding {
    match s {
        "crlf" => LineEnding::CrLf,
        "mixed" => LineEnding::Mixed,
        _ => LineEnding::Lf,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// Several logs opening at once each open the cache on their own thread.
    /// Without a busy wait some of them failed with "database is locked".
    #[test]
    fn many_threads_can_open_and_write_the_cache_at_once() {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("shared.db");
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let db = db.clone();
                let dir = dir.path().to_path_buf();
                std::thread::spawn(move || -> Result<(), String> {
                    let cache = SqliteCache::new(db).map_err(|e| e.to_string())?;
                    let log = dir.join(format!("{i}.log"));
                    std::fs::write(&log, "a\nb\nc\n").map_err(|e| e.to_string())?;
                    let index = crate::infra::index_builder::IndexBuilder::build(
                        &log,
                        Some(FileEncoding::Utf8),
                        |_| {},
                    )
                    .map_err(|e| e.to_string())?;
                    cache.save(&index).map_err(|e| e.to_string())
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap().unwrap();
        }
    }

    fn make_cache(dir: &TempDir) -> SqliteCache {
        SqliteCache::new(dir.path().join("test.db")).unwrap()
    }

    fn make_index(tmp: &TempDir) -> (LineIndex, PathBuf) {
        let log_path = tmp.path().join("test.log");
        let content = b"line1\nline2\nline3\n";
        std::fs::write(&log_path, content).unwrap();

        let index = crate::infra::index_builder::IndexBuilder::build(
            &log_path,
            Some(FileEncoding::Utf8),
            |_| {},
        )
        .unwrap();
        (index, log_path)
    }

    #[test]
    fn save_and_load_round_trip() {
        let tmp = TempDir::new().unwrap();
        let cache = make_cache(&tmp);
        let (index, log_path) = make_index(&tmp);

        cache.save(&index).unwrap();
        let loaded = cache.load(&log_path).unwrap().expect("should be cached");

        assert_eq!(loaded.total_lines, index.total_lines);
        assert_eq!(loaded.len(), index.len());
        for (a, b) in loaded.iter_entries().zip(index.iter_entries()) {
            assert_eq!(a.line_number(), b.line_number());
            assert_eq!(a.byte_offset(), b.byte_offset());
            assert_eq!(a.byte_len, b.byte_len);
        }
    }

    #[test]
    fn varint_offsets_round_trip() {
        let offsets: Vec<u64> = vec![0, 1, 128, 300, 16_384, 5_000_000_000];
        let blob = encode_offsets(&offsets);
        assert_eq!(decode_offsets(&blob, offsets.len()), Some(offsets.clone()));
        // Typical log lines (~80 bytes apart) cost one byte per line.
        let dense: Vec<u64> = (0..1000u64).map(|i| i * 80).collect();
        let dense_blob = encode_offsets(&dense);
        assert!(
            dense_blob.len() <= 1000,
            "80-byte deltas fit in 1 B varints"
        );
        assert_eq!(decode_offsets(&dense_blob, 1000), Some(dense));
    }

    #[test]
    fn corrupt_offset_blob_rejected() {
        // Truncated varint (continuation bit set at end of data).
        assert_eq!(decode_offsets(&[0x80], 1), None);
        // Count mismatch.
        let blob = encode_offsets(&[0, 10]);
        assert_eq!(decode_offsets(&blob, 3), None);
    }

    #[test]
    fn absurd_expected_count_is_a_miss_not_a_panic() {
        // A corrupt total_lines column (e.g. -1 → ~1.8e19 via the as-casts)
        // must degrade to a cache miss, not panic Vec::with_capacity.
        assert_eq!(decode_offsets(&[0x00], usize::MAX), None);
    }

    #[test]
    fn mtime_repaired_after_hash_validated_load() {
        // touch/copy/restore resets the mtime of an UNCHANGED file. The
        // first load pays the full-file hash; it must then repair the
        // stored mtime so later opens take the fast path again.
        let tmp = TempDir::new().unwrap();
        let cache = make_cache(&tmp);
        let (index, log_path) = make_index(&tmp);
        cache.save(&index).unwrap();

        let new_mtime = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(&log_path)
            .unwrap();
        f.set_modified(new_mtime).unwrap();
        drop(f);

        assert!(cache.load(&log_path).unwrap().is_some());

        let stored: i64 = Connection::open(tmp.path().join("test.db"))
            .unwrap()
            .query_row(
                "SELECT last_modified FROM file_metadata WHERE file_path = ?1",
                params![log_path.to_string_lossy().to_string()],
                |r| r.get(0),
            )
            .unwrap();
        let current = mtime_millis(&log_path).unwrap();
        assert_eq!(stored, current, "stored mtime must be repaired");
    }

    #[test]
    fn invalidate_removes_cache() {
        let tmp = TempDir::new().unwrap();
        let cache = make_cache(&tmp);
        let (index, log_path) = make_index(&tmp);

        cache.save(&index).unwrap();
        cache.invalidate(&log_path).unwrap();
        let result = cache.load(&log_path).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn missing_file_returns_none() {
        let tmp = TempDir::new().unwrap();
        let cache = make_cache(&tmp);
        let nonexistent = tmp.path().join("nope.log");
        let result = cache.load(&nonexistent).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn no_cache_entry_returns_none() {
        let tmp = TempDir::new().unwrap();
        let cache = make_cache(&tmp);
        let (_, log_path) = make_index(&tmp);
        // Never saved — should return None
        let result = cache.load(&log_path).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn stale_cache_after_content_change_returns_none() {
        let tmp = TempDir::new().unwrap();
        let cache = make_cache(&tmp);
        let (index, log_path) = make_index(&tmp);

        cache.save(&index).unwrap();

        // Overwrite with different content (forces size and hash mismatch)
        std::fs::write(&log_path, b"completely different content\n").unwrap();

        let result = cache.load(&log_path).unwrap();
        assert!(result.is_none(), "stale cache must return None");
    }

    #[test]
    fn same_size_midfile_edit_invalidates_cache() {
        // N-2 regression: a same-size edit anywhere in the file (here the
        // middle byte) previously slipped through the head/tail window hash
        // and the stale index was served, showing shifted line content.
        let tmp = TempDir::new().unwrap();
        let cache = make_cache(&tmp);
        let (index, log_path) = make_index(&tmp);
        cache.save(&index).unwrap();

        let mut bytes = std::fs::read(&log_path).unwrap();
        let mid = bytes.len() / 2;
        bytes[mid] = if bytes[mid] == b'X' { b'Y' } else { b'X' };
        std::fs::write(&log_path, &bytes).unwrap();
        // Force an mtime change even on coarse-granularity filesystems.
        let new_mtime = std::time::SystemTime::now() + std::time::Duration::from_secs(2);
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(&log_path)
            .unwrap();
        f.set_modified(new_mtime).unwrap();

        let result = cache.load(&log_path).unwrap();
        assert!(
            result.is_none(),
            "same-size mid-file edit must invalidate the cache"
        );
    }

    #[test]
    fn fingerprint_round_trips_through_cache() {
        let tmp = TempDir::new().unwrap();
        let cache = make_cache(&tmp);
        let (index, log_path) = make_index(&tmp);
        let fp = index.fingerprint.expect("builder must set fingerprint");

        cache.save(&index).unwrap();
        let loaded = cache.load(&log_path).unwrap().expect("should be cached");
        assert_eq!(loaded.fingerprint, Some(fp));
    }

    #[test]
    fn old_schema_version_is_wiped() {
        // Entries written under a different user_version must not survive:
        // their hash column has different semantics.
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("test.db");
        let cache = SqliteCache::new(db_path.clone()).unwrap();
        let (index, log_path) = make_index(&tmp);
        cache.save(&index).unwrap();
        drop(cache);

        // Simulate a database from an older app version.
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch("PRAGMA user_version=1;").unwrap();
        drop(conn);

        let cache = SqliteCache::new(db_path).unwrap();
        let result = cache.load(&log_path).unwrap();
        assert!(result.is_none(), "old-version cache rows must be dropped");
    }
}
