use std::fs::File;
use std::path::{Path, PathBuf};

use crate::{
    error::LogViewError,
    infra::encoding::{SlicePosition, decode_bytes_at},
    types::{FileEncoding, LineEntry},
};

/// Only the slice that starts at byte 0 may have its BOM removed (N-12).
pub fn slice_position(byte_offset: u64) -> SlicePosition {
    if byte_offset == 0 {
        SlicePosition::FileStart
    } else {
        SlicePosition::Interior
    }
}

/// Provides byte-level and decoded-line access to a log file.
///
/// Reads are **positioned** (`pread` / `seek_read`) against a single open
/// handle: no seek state, so `&self` is enough and concurrent readers are
/// safe.
///
/// R-1: this used to memory-map the whole file for the reader's lifetime.
/// A mapping is a section object, which
///   * blocks rotation and deletion of the log on Windows for as long as the
///     viewer has the file open, and
///   * turns a truncation by the writer into SIGBUS on Linux — a hard crash
///     from an ordinary `logrotate` run.
///
/// Positioned reads have neither problem, and the OS page cache keeps the
/// throughput difference immaterial for the line-at-a-time access this
/// viewer does.
pub struct FileReader {
    pub path: PathBuf,
    pub encoding: FileEncoding,
    pub file_size: u64,
    file: File,
}

impl FileReader {
    pub fn open(path: &Path, encoding: FileEncoding) -> Result<Self, LogViewError> {
        let file = File::open(path)?;
        let file_size = file.metadata()?.len();

        Ok(Self {
            path: path.to_owned(),
            encoding,
            file_size,
            file,
        })
    }

    /// Read the raw bytes for a line entry.
    ///
    /// A line that extends past the current end of file (the writer
    /// truncated it, or the index is momentarily ahead) yields whatever
    /// bytes are actually there instead of failing the whole read.
    pub fn read_raw(&self, entry: &LineEntry) -> Result<Vec<u8>, LogViewError> {
        self.read_at(entry.byte_offset(), entry.byte_len as usize)
    }

    /// Read up to `len` bytes starting at `offset`.
    pub fn read_at(&self, offset: u64, len: usize) -> Result<Vec<u8>, LogViewError> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let mut buf = vec![0u8; len];
        let mut filled = 0usize;
        while filled < len {
            let n = read_at_platform(&self.file, offset + filled as u64, &mut buf[filled..])?;
            if n == 0 {
                break; // short file — return what exists
            }
            filled += n;
        }
        buf.truncate(filled);
        Ok(buf)
    }

    /// Read and decode a line by its LineEntry.
    pub fn read_line(&self, entry: &LineEntry) -> Result<String, LogViewError> {
        let raw = self.read_raw(entry)?;
        decode_bytes_at(&raw, self.encoding, slice_position(entry.byte_offset())).map(|o| o.text)
    }

    /// Read and decode a line, stripping the trailing newline characters.
    pub fn read_line_stripped(&self, entry: &LineEntry) -> Result<String, LogViewError> {
        let s = self.read_line(entry)?;
        Ok(strip_newline(s))
    }
}

#[cfg(unix)]
fn read_at_platform(file: &File, offset: u64, buf: &mut [u8]) -> Result<usize, LogViewError> {
    use std::os::unix::fs::FileExt;
    Ok(file.read_at(buf, offset)?)
}

#[cfg(windows)]
fn read_at_platform(file: &File, offset: u64, buf: &mut [u8]) -> Result<usize, LogViewError> {
    use std::os::windows::fs::FileExt;
    Ok(file.seek_read(buf, offset)?)
}

#[cfg(not(any(unix, windows)))]
fn read_at_platform(file: &File, offset: u64, buf: &mut [u8]) -> Result<usize, LogViewError> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = file.try_clone()?;
    f.seek(SeekFrom::Start(offset))?;
    Ok(f.read(buf)?)
}

/// Strip trailing `\r\n` or `\n` from a decoded line.
pub fn strip_newline(mut s: String) -> String {
    s.truncate(strip_newline_str(&s).len());
    s
}

/// Borrowing variant of [`strip_newline`] — returns a subslice, no
/// allocation. Prefer this on per-line hot paths (the streaming exporters
/// were cloning every line's String just to drop its newline).
pub fn strip_newline_str(s: &str) -> &str {
    match s.strip_suffix('\n') {
        Some(t) => t.strip_suffix('\r').unwrap_or(t),
        None => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::row_handle::RowHandle;
    use std::io::Write;
    use tempfile::NamedTempFile;

    fn entry(offset: u64, len: u32) -> LineEntry {
        LineEntry {
            row: RowHandle::new(0, 1, offset, 0),
            byte_len: len,
        }
    }

    #[test]
    fn positioned_reads_return_the_right_slice() {
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(b"line1\nline2\nline3\n").unwrap();
        f.flush().unwrap();
        let r = FileReader::open(f.path(), FileEncoding::Utf8).unwrap();
        assert_eq!(r.read_line(&entry(0, 6)).unwrap(), "line1\n");
        assert_eq!(r.read_line(&entry(6, 6)).unwrap(), "line2\n");
        assert_eq!(r.read_line(&entry(12, 6)).unwrap(), "line3\n");
    }

    /// R-1: an entry that reaches past EOF (writer truncated the file under
    /// us) must degrade to a short read, not an error or a crash.
    #[test]
    fn read_past_eof_returns_the_available_bytes() {
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(b"abc").unwrap();
        f.flush().unwrap();
        let r = FileReader::open(f.path(), FileEncoding::Utf8).unwrap();
        assert_eq!(r.read_raw(&entry(0, 100)).unwrap(), b"abc".to_vec());
        assert!(r.read_raw(&entry(99, 10)).unwrap().is_empty());
    }

    /// R-1: with no mapping held, the log can be rotated (renamed) or
    /// removed while the viewer keeps it open.
    #[test]
    fn open_reader_does_not_block_rotation() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("app.log");
        std::fs::write(&path, b"hello\n").unwrap();
        let r = FileReader::open(&path, FileEncoding::Utf8).unwrap();

        std::fs::rename(&path, dir.path().join("app.log.1")).expect("rotation must succeed");
        std::fs::write(&path, b"fresh\n").unwrap();
        std::fs::remove_file(dir.path().join("app.log.1")).expect("removal must succeed");
        drop(r);
    }

    #[test]
    fn empty_file_reads_empty() {
        let f = NamedTempFile::new().unwrap();
        let r = FileReader::open(f.path(), FileEncoding::Utf8).unwrap();
        assert!(r.read_raw(&entry(0, 0)).unwrap().is_empty());
    }
}
