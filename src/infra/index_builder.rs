use std::path::Path;
use std::time::UNIX_EPOCH;

use xxhash_rust::xxh3::Xxh3;

use crate::{
    error::LogViewError,
    infra::encoding::{detect_bom, detect_encoding},
    types::{FileEncoding, LineEnding, LineIndex, SourceFingerprint},
};

const CHUNK_SIZE: usize = 64 * 1024; // 64 KB read buffer

/// Builds a `LineIndex` by scanning the file byte-by-byte in chunks.
pub struct IndexBuilder;

impl IndexBuilder {
    /// Build a `LineIndex` for the given file.
    ///
    /// - `encoding_hint`: if `None`, encoding is auto-detected from BOM / chardetng.
    /// - `progress`: called with the number of bytes processed so far.
    pub fn build(
        path: &Path,
        encoding_hint: Option<FileEncoding>,
        mut progress: impl FnMut(u64),
    ) -> Result<LineIndex, LogViewError> {
        use std::fs::File;
        use std::io::{BufReader, Read};

        let file = File::open(path)?;
        // Capture size AND mtime BEFORE scanning (N-3): a fingerprint taken
        // after the scan describes a possibly-newer file than the entries do.
        let metadata = file.metadata()?;
        let file_size = metadata.len();
        let mtime_millis = metadata
            .modified()
            .unwrap_or(UNIX_EPOCH)
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let mut reader = BufReader::with_capacity(CHUNK_SIZE, file);

        // Read a small head to detect encoding/BOM
        let mut head = vec![0u8; CHUNK_SIZE.min(4096)];
        let _head_len = {
            let n = reader.read(&mut head)?;
            head.truncate(n);
            n
        };

        let (encoding, bom_skip) = if let Some(hint) = encoding_hint {
            let skip = detect_bom(&head).map(|(_, s)| s).unwrap_or(0);
            (hint, skip)
        } else {
            let enc = detect_encoding(&head);
            let skip = detect_bom(&head).map(|(_, s)| s).unwrap_or(0);
            (enc, skip)
        };

        // Re-open for the actual scan (we consumed some bytes above)
        let file2 = std::fs::File::open(path)?;
        let mut reader2 = BufReader::with_capacity(CHUNK_SIZE, file2);

        match encoding {
            FileEncoding::Utf16Le | FileEncoding::Utf16Be => build_utf16_index(
                path,
                file_size,
                mtime_millis,
                encoding,
                bom_skip,
                encoding == FileEncoding::Utf16Be,
                &mut reader2,
                &mut progress,
            ),
            _ => {
                // UTF-8, UTF-8 BOM, Shift_JIS, EUC-JP — all have
                // ASCII-compatible newline bytes.
                build_byte_index(
                    path,
                    file_size,
                    mtime_millis,
                    encoding,
                    bom_skip,
                    &mut reader2,
                    &mut progress,
                )
            }
        }
    }
}

/// Result of re-scanning only the tail of a growing file (R-1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexTail {
    /// Offset the scan resumed from — always the start of the previously
    /// last line, because an append may have completed it.
    pub from_offset: u64,
    /// Line-start offsets from `from_offset` to EOF, inclusive of
    /// `from_offset` itself.
    pub new_offsets: Vec<u64>,
    /// File size observed at the end of the scan.
    pub scanned_size: u64,
    pub lf_count: u64,
    pub crlf_count: u64,
}

impl IndexBuilder {
    /// Scan `path` from `from_offset` to EOF and return the line starts
    /// found there.
    ///
    /// Used by the follow / reload path so appending to a 1 GB log costs the
    /// size of the append rather than a full re-index. The caller is
    /// responsible for having established that the file only grew
    /// (see [`crate::domain::log_file::FileChange`]).
    #[expect(clippy::too_many_lines, clippy::excessive_nesting, reason = "legacy")]
    pub fn scan_tail(
        path: &Path,
        encoding: FileEncoding,
        from_offset: u64,
    ) -> Result<IndexTail, LogViewError> {
        use std::fs::File;
        use std::io::{BufReader, Read, Seek, SeekFrom};

        let mut file = File::open(path)?;
        let file_size = file.metadata()?.len();
        let from_offset = from_offset.min(file_size);
        file.seek(SeekFrom::Start(from_offset))?;
        let mut reader = BufReader::with_capacity(CHUNK_SIZE, file);

        let mut new_offsets = vec![from_offset];
        let mut buf = vec![0u8; CHUNK_SIZE];
        let mut byte_offset = from_offset;
        let mut lf_count = 0u64;
        let mut crlf_count = 0u64;
        let mut prev_was_cr = false;
        // UTF-16 newlines are 2-byte code units; the resume offset is a line
        // start, so it is code-unit aligned and a byte scan for 0x0A would
        // also hit the high byte of unrelated characters. Track parity.
        let two_byte = matches!(encoding, FileEncoding::Utf16Le | FileEncoding::Utf16Be);
        let big_endian = encoding == FileEncoding::Utf16Be;
        let mut carry: Option<u8> = None;

        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            if two_byte {
                let mut on_code_unit = |cu: u16, cu_offset: u64| {
                    if cu == 0x000A {
                        if prev_was_cr {
                            crlf_count += 1;
                        } else {
                            lf_count += 1;
                        }
                        new_offsets.push(cu_offset + 2);
                        prev_was_cr = false;
                    } else {
                        prev_was_cr = cu == 0x000D;
                    }
                };
                let mut i = 0usize;
                if let Some(lo) = carry.take() {
                    let cu = if big_endian {
                        u16::from_be_bytes([lo, buf[0]])
                    } else {
                        u16::from_le_bytes([lo, buf[0]])
                    };
                    on_code_unit(cu, byte_offset - 1);
                    i = 1;
                }
                while i + 1 < n {
                    let cu = if big_endian {
                        u16::from_be_bytes([buf[i], buf[i + 1]])
                    } else {
                        u16::from_le_bytes([buf[i], buf[i + 1]])
                    };
                    on_code_unit(cu, byte_offset + i as u64);
                    i += 2;
                }
                if i < n {
                    carry = Some(buf[i]);
                }
            } else {
                for (i, &b) in buf[..n].iter().enumerate() {
                    if b == b'\n' {
                        if prev_was_cr {
                            crlf_count += 1;
                        } else {
                            lf_count += 1;
                        }
                        new_offsets.push(byte_offset + i as u64 + 1);
                        prev_was_cr = false;
                    } else {
                        prev_was_cr = b == b'\r';
                    }
                }
            }
            byte_offset += n as u64;
        }

        let scanned_size = file_size.max(byte_offset);
        // A trailing newline produced an offset equal to EOF: that is not a
        // line, it is the position the next append will start at.
        if new_offsets.last().copied() == Some(scanned_size) && new_offsets.len() > 1 {
            new_offsets.pop();
        }

        Ok(IndexTail {
            from_offset,
            new_offsets,
            scanned_size,
            lf_count,
            crlf_count,
        })
    }
}

/// Build index for encodings where newlines are single bytes (UTF-8, Shift_JIS).
#[expect(clippy::too_many_arguments, reason = "legacy")]
fn build_byte_index(
    path: &Path,
    file_size: u64,
    mtime_millis: i64,
    encoding: FileEncoding,
    bom_skip: usize,
    reader: &mut impl std::io::Read,
    progress: &mut impl FnMut(u64),
) -> Result<LineIndex, LogViewError> {
    let mut offsets: Vec<u64> = Vec::new();
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut byte_offset: u64 = 0;
    let mut line_start: u64 = bom_skip as u64;
    let mut lf_count: u64 = 0;
    let mut crlf_count: u64 = 0;
    let mut prev_was_cr = false;
    // Full-file hash computed on the same pass that builds the entries (N-2):
    // the scan touches every byte anyway, so this is nearly free and — unlike
    // a head/tail window — catches same-size mid-file edits.
    let mut hasher = Xxh3::new();

    // Skip BOM bytes
    if bom_skip > 0 {
        let mut skip_buf = vec![0u8; bom_skip];
        reader.read_exact(&mut skip_buf)?;
        hasher.update(&skip_buf);
        byte_offset = bom_skip as u64;
    }

    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);

        for (i, &b) in buf[..n].iter().enumerate() {
            let abs_offset = byte_offset + i as u64;

            if b == b'\n' {
                offsets.push(line_start);
                if prev_was_cr {
                    crlf_count += 1;
                } else {
                    lf_count += 1;
                }
                line_start = abs_offset + 1;
                prev_was_cr = false;
            } else {
                prev_was_cr = b == b'\r';
            }
        }

        byte_offset += n as u64;
        progress(byte_offset);
    }

    // The scan reads to EOF, which can exceed the pre-scan `file_size` when
    // the file is being appended to. The index must address what was
    // actually scanned — synthesizing the last line's length from the stale
    // size would render it as 0 bytes. (The fingerprint keeps the pre-scan
    // size: an appended file must fail validation and rebuild next open.)
    let scanned_size = file_size.max(byte_offset);

    // Last line (no trailing newline); an empty file still gets one
    // zero-length line so the viewer has something to address.
    if line_start < scanned_size || offsets.is_empty() {
        offsets.push(line_start);
    }

    let line_ending = determine_line_ending(lf_count, crlf_count);

    Ok(LineIndex::from_offsets(
        path.to_owned(),
        scanned_size,
        encoding,
        line_ending,
        offsets,
        Some(SourceFingerprint {
            file_size,
            mtime_millis,
            content_hash: hasher.digest(),
        }),
    ))
}

/// Build index for UTF-16 files (LE or BE).
/// Scans 2-byte code units for newline characters.
#[expect(clippy::too_many_lines, clippy::too_many_arguments, reason = "legacy")]
fn build_utf16_index(
    path: &Path,
    file_size: u64,
    mtime_millis: i64,
    encoding: FileEncoding,
    bom_skip: usize,
    big_endian: bool,
    reader: &mut impl std::io::Read,
    progress: &mut impl FnMut(u64),
) -> Result<LineIndex, LogViewError> {
    let mut hasher = Xxh3::new();

    // Skip BOM
    if bom_skip > 0 {
        let mut skip_buf = vec![0u8; bom_skip];
        reader.read_exact(&mut skip_buf)?;
        hasher.update(&skip_buf);
    }

    let mut offsets: Vec<u64> = Vec::new();
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut byte_offset: u64 = bom_skip as u64;
    let mut line_start: u64 = bom_skip as u64;
    let mut lf_count: u64 = 0;
    let mut crlf_count: u64 = 0;
    let mut leftover: Option<u8> = None;
    let mut prev_was_cr = false;

    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);

        let mut i = 0;
        // If we had a leftover byte from last chunk, pair it with buf[0]
        let _start_i = if let Some(lo) = leftover.take() {
            let b1 = lo;
            let b2 = buf[0];
            let cu = if big_endian {
                u16::from_be_bytes([b1, b2])
            } else {
                u16::from_le_bytes([b1, b2])
            };
            process_utf16_codeunit(
                cu,
                &mut offsets,
                &mut line_start,
                &mut lf_count,
                &mut crlf_count,
                &mut prev_was_cr,
                byte_offset - 1, // byte_offset of b1
            );
            // N-13: `byte_offset` is advanced by the FULL chunk length at the
            // end of the loop, and `b2` is `buf[0]` of that chunk. Adding one
            // here counted the carry byte's partner twice, shifting every
            // subsequent line offset by +1 for the rest of the file.
            i = 1;
            1
        } else {
            0
        };

        while i + 1 < n {
            let b1 = buf[i];
            let b2 = buf[i + 1];
            let cu = if big_endian {
                u16::from_be_bytes([b1, b2])
            } else {
                u16::from_le_bytes([b1, b2])
            };
            let cu_offset = byte_offset + i as u64;
            process_utf16_codeunit(
                cu,
                &mut offsets,
                &mut line_start,
                &mut lf_count,
                &mut crlf_count,
                &mut prev_was_cr,
                cu_offset,
            );
            i += 2;
        }

        if i < n {
            leftover = Some(buf[i]);
        }

        byte_offset += n as u64;
        progress(byte_offset);
    }

    // Same appended-during-scan handling as the byte path: the index must
    // address the bytes actually scanned, while the fingerprint keeps the
    // pre-scan size for validation.
    let scanned_size = file_size.max(byte_offset);

    // Last line
    if line_start < scanned_size || offsets.is_empty() {
        offsets.push(line_start);
    }

    let line_ending = determine_line_ending(lf_count, crlf_count);

    Ok(LineIndex::from_offsets(
        path.to_owned(),
        scanned_size,
        encoding,
        line_ending,
        offsets,
        Some(SourceFingerprint {
            file_size,
            mtime_millis,
            content_hash: hasher.digest(),
        }),
    ))
}

/// Process a single UTF-16 code unit for newline detection.
#[inline]
#[expect(clippy::too_many_arguments, reason = "legacy")]
fn process_utf16_codeunit(
    cu: u16,
    offsets: &mut Vec<u64>,
    line_start: &mut u64,
    lf_count: &mut u64,
    crlf_count: &mut u64,
    prev_was_cr: &mut bool,
    cu_byte_offset: u64,
) {
    if cu == 0x000A {
        // LF
        offsets.push(*line_start);
        if *prev_was_cr {
            *crlf_count += 1;
        } else {
            *lf_count += 1;
        }
        *line_start = cu_byte_offset + 2;
        *prev_was_cr = false;
    } else {
        *prev_was_cr = cu == 0x000D;
    }
}

pub fn determine_line_ending(lf_count: u64, crlf_count: u64) -> LineEnding {
    match (lf_count > 0, crlf_count > 0) {
        (true, false) => LineEnding::Lf,
        (false, true) => LineEnding::CrLf,
        (true, true) => LineEnding::Mixed,
        (false, false) => LineEnding::Lf, // no newlines — treat as LF
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    fn build(content: &[u8], hint: Option<FileEncoding>) -> LineIndex {
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(content).unwrap();
        f.flush().unwrap();
        IndexBuilder::build(f.path(), hint, |_| {}).unwrap()
    }

    #[test]
    fn utf8_lf_basic() {
        let idx = build(b"line1\nline2\nline3\n", None);
        assert_eq!(idx.total_lines, 3);
        assert_eq!(idx.entry_at(0).unwrap().byte_offset(), 0);
        assert_eq!(idx.entry_at(0).unwrap().byte_len, 6); // "line1\n"
        assert_eq!(idx.entry_at(1).unwrap().byte_offset(), 6);
        assert_eq!(idx.line_ending, LineEnding::Lf);
    }

    #[test]
    fn utf8_crlf() {
        let idx = build(b"line1\r\nline2\r\n", None);
        assert_eq!(idx.total_lines, 2);
        assert_eq!(idx.line_ending, LineEnding::CrLf);
        assert_eq!(idx.entry_at(0).unwrap().byte_len, 7); // "line1\r\n"
    }

    #[test]
    fn utf8_mixed_line_endings() {
        let idx = build(b"line1\nline2\r\n", None);
        assert_eq!(idx.total_lines, 2);
        assert_eq!(idx.line_ending, LineEnding::Mixed);
    }

    #[test]
    fn last_line_without_newline() {
        let idx = build(b"line1\nline2", None);
        assert_eq!(idx.total_lines, 2);
        let last = idx.entry_at(1).unwrap();
        assert_eq!(last.byte_offset(), 6);
        assert_eq!(last.byte_len, 5); // "line2"
    }

    #[test]
    fn empty_file() {
        let idx = build(b"", None);
        // Empty file: one entry with zero length
        assert_eq!(idx.total_lines, 1);
        assert_eq!(idx.entry_at(0).unwrap().byte_len, 0);
    }

    #[test]
    fn single_line_no_newline() {
        let idx = build(b"hello", None);
        assert_eq!(idx.total_lines, 1);
        assert_eq!(idx.entry_at(0).unwrap().byte_offset(), 0);
        assert_eq!(idx.entry_at(0).unwrap().byte_len, 5);
    }

    #[test]
    fn nul_bytes_dont_corrupt_line_count() {
        // NUL bytes must be treated as regular data bytes, not line terminators
        let content = b"line1\x00data\nline2\n";
        let idx = build(content, None);
        assert_eq!(idx.total_lines, 2);
    }

    #[test]
    fn binary_mixed_no_panic() {
        let content: &[u8] = &[b'O', b'K', 0x00, 0xFF, 0xFE, b'\n', b'x', b'\n'];
        let idx = build(content, None);
        assert_eq!(idx.total_lines, 2);
    }

    #[test]
    fn utf8_bom_skipped() {
        // BOM (3 bytes) + "line1\nline2\n"
        let content = b"\xEF\xBB\xBFline1\nline2\n";
        let idx = build(content, Some(FileEncoding::Utf8Bom));
        assert_eq!(idx.total_lines, 2);
        // First line starts after BOM
        assert_eq!(idx.entry_at(0).unwrap().byte_offset(), 3);
    }

    #[test]
    fn utf16le_basic() {
        // "AB\nCD\n" in UTF-16 LE
        // A=0x0041, B=0x0042, \n=0x000A, C=0x0043, D=0x0044, \n=0x000A
        let content: &[u8] = &[
            0x41, 0x00, 0x42, 0x00, 0x0A, 0x00, 0x43, 0x00, 0x44, 0x00, 0x0A, 0x00,
        ];
        let idx = build(content, Some(FileEncoding::Utf16Le));
        assert_eq!(idx.total_lines, 2);
        assert_eq!(idx.entry_at(0).unwrap().byte_offset(), 0);
        assert_eq!(idx.entry_at(0).unwrap().byte_len, 6); // 3 code units × 2 bytes
    }

    #[test]
    fn utf16be_basic() {
        // "AB\n" in UTF-16 BE
        let content: &[u8] = &[0x00, 0x41, 0x00, 0x42, 0x00, 0x0A];
        let idx = build(content, Some(FileEncoding::Utf16Be));
        assert_eq!(idx.total_lines, 1);
        assert_eq!(idx.entry_at(0).unwrap().byte_offset(), 0);
        assert_eq!(idx.entry_at(0).unwrap().byte_len, 6);
    }

    /// A `Read` that hands back at most `max` bytes per call, so the chunk
    /// boundaries fall on arbitrary (including odd) positions.
    struct ShortReader<'a> {
        data: &'a [u8],
        pos: usize,
        max: usize,
    }

    impl std::io::Read for ShortReader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.max.min(buf.len()).min(self.data.len() - self.pos);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    /// N-13: a chunk boundary at an odd byte offset left one carry byte over.
    /// The old code advanced `byte_offset` for that byte AND for the full
    /// next chunk, shifting every following line offset by +1.
    #[test]
    fn utf16_index_survives_short_reads_at_any_boundary() {
        let text = "AB\nCDE\n日本\nlast line\n";
        for big_endian in [false, true] {
            let content: Vec<u8> = if big_endian {
                text.encode_utf16().flat_map(u16::to_be_bytes).collect()
            } else {
                text.encode_utf16().flat_map(u16::to_le_bytes).collect()
            };
            let encoding = if big_endian {
                FileEncoding::Utf16Be
            } else {
                FileEncoding::Utf16Le
            };
            let mut f = NamedTempFile::new().unwrap();
            f.write_all(&content).unwrap();
            f.flush().unwrap();

            let whole = build(&content, Some(encoding));
            let expected: Vec<u64> = whole.offsets().to_vec();

            for max in 1..=9usize {
                let mut reader = ShortReader {
                    data: &content,
                    pos: 0,
                    max,
                };
                let mut progress = |_: u64| {};
                let idx = build_utf16_index(
                    f.path(),
                    content.len() as u64,
                    0,
                    encoding,
                    0,
                    big_endian,
                    &mut reader,
                    &mut progress,
                )
                .unwrap();
                assert_eq!(
                    idx.offsets(),
                    expected.as_slice(),
                    "short read of {max} byte(s), big_endian={big_endian}"
                );
            }
        }
    }

    #[test]
    fn line_numbers_are_one_based() {
        let idx = build(b"a\nb\nc\n", None);
        assert_eq!(idx.entry_at(0).unwrap().line_number(), 1);
        assert_eq!(idx.entry_at(1).unwrap().line_number(), 2);
        assert_eq!(idx.entry_at(2).unwrap().line_number(), 3);
    }
}
