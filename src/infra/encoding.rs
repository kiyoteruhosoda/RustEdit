//! Encoding Context (DDD Bounded Context).
//!
//! Responsible for converting byte sequences into string representations. It does not take on
//! Query/Presentation concerns and is used by Application/Infra through `EncodingPort`.

use chardetng::EncodingDetector;
use encoding_rs::{EUC_JP, SHIFT_JIS, UTF_8};

use crate::types::DecodeIndexBasis;
use crate::{error::LogViewError, types::FileEncoding};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeFailureState {
    Clean,
    ReplacedInvalidSequence,
}

#[derive(Debug, Clone)]
pub struct DecodeOutcome {
    pub text: String,
    pub failure_state: DecodeFailureState,
    pub index_basis: DecodeIndexBasis,
}

/// Where the byte slice handed to a decoder sits in its source file.
///
/// A BOM is a property of the FILE, not of every line: stripping U+FEFF from
/// each decoded slice deleted the first character of every concatenated
/// segment and shifted spans/exports by 3 bytes (N-12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SlicePosition {
    /// The slice starts at byte 0 of the file — a leading BOM is metadata.
    FileStart,
    /// Anywhere else. A leading U+FEFF is DATA and must be preserved.
    #[default]
    Interior,
}

pub trait EncodingPort: Send + Sync {
    fn decode(&self, raw: &[u8], encoding: FileEncoding) -> Result<DecodeOutcome, LogViewError>;
}

pub struct DefaultEncodingPort;

impl EncodingPort for DefaultEncodingPort {
    fn decode(&self, raw: &[u8], encoding: FileEncoding) -> Result<DecodeOutcome, LogViewError> {
        decode_bytes(raw, encoding)
    }
}

// BOM byte sequences
const BOM_UTF8: &[u8] = &[0xEF, 0xBB, 0xBF];
const BOM_UTF16LE: &[u8] = &[0xFF, 0xFE];
const BOM_UTF16BE: &[u8] = &[0xFE, 0xFF];

/// Detect encoding from BOM. Returns the encoding and the number of BOM bytes to skip.
pub fn detect_bom(bytes: &[u8]) -> Option<(FileEncoding, usize)> {
    if bytes.starts_with(BOM_UTF8) {
        return Some((FileEncoding::Utf8Bom, 3));
    }
    if bytes.starts_with(BOM_UTF16LE) {
        return Some((FileEncoding::Utf16Le, 2));
    }
    if bytes.starts_with(BOM_UTF16BE) {
        return Some((FileEncoding::Utf16Be, 2));
    }
    None
}

/// Auto-detect encoding using BOM first, then chardetng statistical detection.
/// Returns the detected encoding (BOM offset not considered here).
pub fn detect_encoding(bytes: &[u8]) -> FileEncoding {
    let pipeline = EncodingDetectionPipeline::default();
    pipeline.detect(bytes)
}

trait EncodingDetectionStage {
    fn detect(&self, bytes: &[u8]) -> Option<FileEncoding>;
}

struct EncodingDetectionPipeline {
    stages: Vec<Box<dyn EncodingDetectionStage + Send + Sync>>,
}

impl EncodingDetectionPipeline {
    fn detect(&self, bytes: &[u8]) -> FileEncoding {
        self.stages
            .iter()
            .find_map(|stage| stage.detect(bytes))
            .unwrap_or(FileEncoding::Utf8)
    }
}

impl Default for EncodingDetectionPipeline {
    fn default() -> Self {
        Self {
            stages: vec![
                Box::new(BomDetectionStage),
                // Must run before the statistical stages: NUL bytes are
                // valid UTF-8, so BOM-less UTF-16 sails through both
                // `from_utf8` and chardetng as "UTF-8" (N-1).
                Box::new(Utf16HeuristicStage),
                Box::new(ChardetDetectionStage),
                Box::new(JapaneseFallbackStage),
            ],
        }
    }
}

struct BomDetectionStage;
impl EncodingDetectionStage for BomDetectionStage {
    fn detect(&self, bytes: &[u8]) -> Option<FileEncoding> {
        detect_bom(bytes).map(|(enc, _)| enc)
    }
}

/// Detect BOM-less UTF-16 by the position parity of NUL bytes: mostly-ASCII
/// text encoded as UTF-16LE has a NUL at every odd byte offset ("E\0R\0…"),
/// UTF-16BE at every even offset. Genuine UTF-8/Shift_JIS text essentially
/// never contains NULs, so a high one-sided NUL ratio is a strong signal.
struct Utf16HeuristicStage;

/// Minimum fraction of code units whose expected byte is NUL.
const UTF16_NUL_RATIO_MIN: f64 = 0.30;
/// The opposite parity must have at most this fraction of the dominant one
/// (both-sided NULs suggest binary data, not UTF-16 text).
const UTF16_PARITY_DOMINANCE: f64 = 0.25;

impl EncodingDetectionStage for Utf16HeuristicStage {
    fn detect(&self, bytes: &[u8]) -> Option<FileEncoding> {
        let len = bytes.len() & !1;
        if len < 4 {
            return None;
        }
        let mut nul_even = 0usize; // NUL at even offsets → UTF-16BE high bytes
        let mut nul_odd = 0usize; // NUL at odd offsets → UTF-16LE high bytes
        let (pairs, _) = bytes[..len].as_chunks::<2>();
        for pair in pairs {
            if pair[0] == 0 {
                nul_even += 1;
            }
            if pair[1] == 0 {
                nul_odd += 1;
            }
        }
        let units = (len / 2) as f64;
        let ratio_even = nul_even as f64 / units;
        let ratio_odd = nul_odd as f64 / units;
        if ratio_odd >= UTF16_NUL_RATIO_MIN && ratio_even <= ratio_odd * UTF16_PARITY_DOMINANCE {
            Some(FileEncoding::Utf16Le)
        } else if ratio_even >= UTF16_NUL_RATIO_MIN
            && ratio_odd <= ratio_even * UTF16_PARITY_DOMINANCE
        {
            Some(FileEncoding::Utf16Be)
        } else {
            None
        }
    }
}

struct ChardetDetectionStage;
impl EncodingDetectionStage for ChardetDetectionStage {
    fn detect(&self, bytes: &[u8]) -> Option<FileEncoding> {
        let mut detector = EncodingDetector::new();
        let enough = detector.feed(bytes, true);
        let enc = detector.guess(None, enough);

        if enc == SHIFT_JIS {
            Some(FileEncoding::ShiftJis)
        } else if enc == UTF_8 {
            Some(FileEncoding::Utf8)
        } else {
            None
        }
    }
}

/// Fallback for Japanese logs that are frequently EUC-JP/CP932 and sometimes
/// misdetected as UTF-8 by statistical detection when sample size is small.
struct JapaneseFallbackStage;
impl EncodingDetectionStage for JapaneseFallbackStage {
    fn detect(&self, bytes: &[u8]) -> Option<FileEncoding> {
        if std::str::from_utf8(bytes).is_ok() {
            return Some(FileEncoding::Utf8);
        }

        let (decoded_euc, _, had_errors_euc) = EUC_JP.decode(bytes);
        let (decoded_sjis, _, had_errors_sjis) = SHIFT_JIS.decode(bytes);

        if had_errors_sjis && had_errors_euc {
            return Some(FileEncoding::Utf8);
        }

        let jp_score_euc = score_japanese_text(&decoded_euc);
        let jp_score_sjis = score_japanese_text(&decoded_sjis);

        if !had_errors_sjis && (had_errors_euc || jp_score_sjis >= jp_score_euc) {
            Some(FileEncoding::ShiftJis)
        } else if !had_errors_euc {
            // EUC-JP is a first-class encoding (R-6): reporting CP932 here
            // guaranteed mojibake for every EUC-JP log.
            Some(FileEncoding::EucJp)
        } else {
            Some(FileEncoding::Utf8)
        }
    }
}

fn score_japanese_text(s: &str) -> usize {
    s.chars()
        .filter(|c| {
            matches!(
                *c,
                '\u{3040}'..='\u{309F}' // Hiragana
                    | '\u{30A0}'..='\u{30FF}' // Katakana
                    | '\u{4E00}'..='\u{9FFF}' // CJK Unified Ideographs
            )
        })
        .count()
}

/// Decode a raw byte slice to a String using the given encoding.
///
/// - Invalid/unmappable bytes are replaced with U+FFFD.
/// - NUL bytes (0x00) that survive decoding are replaced with the literal string `\x00`.
/// - Never panics or returns an error for malformed input.
pub fn decode_bytes(raw: &[u8], encoding: FileEncoding) -> Result<DecodeOutcome, LogViewError> {
    decode_bytes_at(raw, encoding, SlicePosition::Interior)
}

/// [`decode_bytes`] with explicit knowledge of where `raw` starts in the file.
///
/// Only a slice that begins at byte 0 gets its BOM removed (N-12).
pub fn decode_bytes_at(
    raw: &[u8],
    encoding: FileEncoding,
    position: SlicePosition,
) -> Result<DecodeOutcome, LogViewError> {
    let at_start = position == SlicePosition::FileStart;
    let (s, had_errors) = match encoding {
        FileEncoding::Utf8 => decode_utf8(raw),
        FileEncoding::Utf8Bom => {
            let data = if at_start {
                raw.strip_prefix(BOM_UTF8).unwrap_or(raw)
            } else {
                raw
            };
            decode_utf8(data)
        }
        FileEncoding::Utf16Le => decode_utf16(strip_utf16_bom(raw, at_start, false), false)?,
        FileEncoding::Utf16Be => decode_utf16(strip_utf16_bom(raw, at_start, true), true)?,
        FileEncoding::ShiftJis => decode_with_encoding_rs(raw, SHIFT_JIS),
        FileEncoding::EucJp => decode_with_encoding_rs(raw, EUC_JP),
    };
    Ok(DecodeOutcome {
        text: replace_nul(s),
        failure_state: if had_errors {
            DecodeFailureState::ReplacedInvalidSequence
        } else {
            DecodeFailureState::Clean
        },
        index_basis: DecodeIndexBasis::Utf8CharIndex,
    })
}

/// Encode UTF-8 text into the byte form requested for an export (R-6).
///
/// The BOM (when the target asks for one) is written once by the caller, not
/// per fragment, so this function only converts the payload. Characters with
/// no CP932 representation become the encoder's numeric-reference fallback
/// rather than failing the export.
pub fn encode_text(text: &str, encoding: crate::types::ExportEncoding) -> Vec<u8> {
    use crate::types::ExportEncoding;
    match encoding {
        ExportEncoding::Utf8 | ExportEncoding::Utf8Bom => text.as_bytes().to_vec(),
        ExportEncoding::Cp932 => {
            let (bytes, _, _) = SHIFT_JIS.encode(text);
            bytes.into_owned()
        }
    }
}

/// Drop a UTF-16 BOM, but only from a slice that starts the file (N-12).
fn strip_utf16_bom(raw: &[u8], at_start: bool, big_endian: bool) -> &[u8] {
    if !at_start {
        return raw;
    }
    let bom = if big_endian { BOM_UTF16BE } else { BOM_UTF16LE };
    raw.strip_prefix(bom).unwrap_or(raw)
}

/// Decode raw bytes as UTF-8, replacing invalid sequences with U+FFFD.
fn decode_utf8(raw: &[u8]) -> (String, bool) {
    let cow = String::from_utf8_lossy(raw);
    let had_errors = matches!(cow, std::borrow::Cow::Owned(_));
    (cow.into_owned(), had_errors)
}

/// Decode raw bytes as UTF-16 LE or BE, replacing invalid codepoints with U+FFFD.
fn decode_utf16(raw: &[u8], big_endian: bool) -> Result<(String, bool), LogViewError> {
    let had_odd_trailing = !raw.len().is_multiple_of(2);
    let bytes = if had_odd_trailing {
        // Odd byte count — decode all complete u16 units and mark corruption.
        &raw[..raw.len() - 1]
    } else {
        raw
    };
    let u16s: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| {
            if big_endian {
                u16::from_be_bytes(*b)
            } else {
                u16::from_le_bytes(*b)
            }
        })
        .collect();
    let had_errors = had_odd_trailing || String::from_utf16(&u16s).is_err();
    let s = String::from_utf16_lossy(&u16s).to_owned();
    Ok((s, had_errors))
}

/// Decode raw bytes using encoding_rs (e.g. Shift_JIS), replacing invalid bytes with U+FFFD.
fn decode_with_encoding_rs(raw: &[u8], enc: &'static encoding_rs::Encoding) -> (String, bool) {
    let (cow, _, had_errors) = enc.decode(raw);
    (cow.into_owned(), had_errors)
}

/// Replace NUL bytes (U+0000) in a decoded string with the visible marker `\x00`.
fn replace_nul(s: String) -> String {
    if s.contains('\x00') {
        s.replace('\x00', "\\x00")
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bom_utf8_detected() {
        let bytes = b"\xEF\xBB\xBFhello";
        let (enc, skip) = detect_bom(bytes).unwrap();
        assert_eq!(enc, FileEncoding::Utf8Bom);
        assert_eq!(skip, 3);
    }

    #[test]
    fn bom_utf16le_detected() {
        let bytes = b"\xFF\xFEhello";
        let (enc, skip) = detect_bom(bytes).unwrap();
        assert_eq!(enc, FileEncoding::Utf16Le);
        assert_eq!(skip, 2);
    }

    #[test]
    fn bom_utf16be_detected() {
        let bytes = b"\xFE\xFF\x00h";
        let (enc, skip) = detect_bom(bytes).unwrap();
        assert_eq!(enc, FileEncoding::Utf16Be);
        assert_eq!(skip, 2);
    }

    #[test]
    fn no_bom_returns_none() {
        assert!(detect_bom(b"hello world").is_none());
    }

    #[test]
    fn decode_utf8_basic() {
        let raw = b"hello world";
        let s = decode_bytes(raw, FileEncoding::Utf8).unwrap().text;
        assert_eq!(s, "hello world");
    }

    #[test]
    fn decode_utf8_bom_strips_bom_at_file_start() {
        let raw = b"\xEF\xBB\xBFhello";
        let s = decode_bytes_at(raw, FileEncoding::Utf8Bom, SlicePosition::FileStart)
            .unwrap()
            .text;
        assert_eq!(s, "hello");
    }

    /// N-12: `cat a.log b.log` where both have a BOM used to lose the first
    /// character of every line that happened to start with U+FEFF — and every
    /// line of the second file. Interior slices keep U+FEFF as data.
    #[test]
    fn decode_utf8_bom_keeps_feff_in_interior_slices() {
        let raw = b"\xEF\xBB\xBFsecond file first line";
        let s = decode_bytes(raw, FileEncoding::Utf8Bom).unwrap().text;
        assert_eq!(s, "\u{FEFF}second file first line");
        assert_eq!(
            s.len(),
            raw.len(),
            "no bytes may disappear from an interior slice"
        );
    }

    #[test]
    fn decode_utf16_bom_only_stripped_at_file_start() {
        // U+FEFF then 'A' in UTF-16LE.
        let raw: &[u8] = &[0xFF, 0xFE, 0x41, 0x00];
        assert_eq!(
            decode_bytes_at(raw, FileEncoding::Utf16Le, SlicePosition::FileStart)
                .unwrap()
                .text,
            "A"
        );
        assert_eq!(
            decode_bytes(raw, FileEncoding::Utf16Le).unwrap().text,
            "\u{FEFF}A"
        );
    }

    #[test]
    fn decode_eucjp_japanese() {
        // EUC-JP for "日本語"
        let raw: &[u8] = &[0xC6, 0xFC, 0xCB, 0xDC, 0xB8, 0xEC];
        let s = decode_bytes(raw, FileEncoding::EucJp).unwrap().text;
        assert_eq!(s, "日本語");
    }

    #[test]
    fn detect_encoding_eucjp_from_japanese_bytes() {
        // R-6: EUC-JP used to be detected then reported as CP932, which
        // guaranteed mojibake.
        let raw: &[u8] = &[
            0xC6, 0xFC, 0xCB, 0xDC, 0xB8, 0xEC, 0xA4, 0xCE, 0xA5, 0xED, 0xA5, 0xB0, b'\n',
        ];
        assert_eq!(detect_encoding(raw), FileEncoding::EucJp);
    }

    #[test]
    fn decode_utf8_invalid_bytes_replaced() {
        // 0xFF is not valid UTF-8
        let raw = b"hello\xFF world";
        let s = decode_bytes(raw, FileEncoding::Utf8).unwrap().text;
        assert!(
            s.contains('\u{FFFD}'),
            "expected replacement char, got: {:?}",
            s
        );
        assert!(!s.contains('\u{FF}'), "raw byte must not survive");
    }

    #[test]
    fn decode_utf16le_basic() {
        // "AB" in UTF-16 LE: 0x41 0x00 0x42 0x00
        let raw: &[u8] = &[0x41, 0x00, 0x42, 0x00];
        let s = decode_bytes(raw, FileEncoding::Utf16Le).unwrap().text;
        assert_eq!(s, "AB");
    }

    #[test]
    fn decode_utf16be_basic() {
        // "AB" in UTF-16 BE: 0x00 0x41 0x00 0x42
        let raw: &[u8] = &[0x00, 0x41, 0x00, 0x42];
        let s = decode_bytes(raw, FileEncoding::Utf16Be).unwrap().text;
        assert_eq!(s, "AB");
    }

    #[test]
    fn decode_utf16le_odd_length_no_panic() {
        // Odd byte count should not panic
        let raw: &[u8] = &[0x41, 0x00, 0x42];
        let s = decode_bytes(raw, FileEncoding::Utf16Le).unwrap().text;
        assert_eq!(s, "A"); // trailing byte is dropped
    }

    #[test]
    fn decode_shiftjis_japanese() {
        // Shift_JIS for "日本語" (nihongo)
        // Using known Shift_JIS bytes
        let raw: &[u8] = &[0x93, 0xFA, 0x96, 0x7B, 0x8C, 0xEA];
        let s = decode_bytes(raw, FileEncoding::ShiftJis).unwrap().text;
        assert_eq!(s, "日本語");
    }

    #[test]
    fn decode_shiftjis_fullwidth_space() {
        // Shift_JIS fullwidth space is 0x81 0x40
        let raw: &[u8] = &[0x81, 0x40];
        let s = decode_bytes(raw, FileEncoding::ShiftJis).unwrap().text;
        // U+3000 is ideographic space (fullwidth space)
        assert!(
            s.contains('\u{3000}') || s.contains('\u{0020}'),
            "expected fullwidth or regular space, got: {:?}",
            s
        );
    }

    #[test]
    fn nul_byte_replaced_with_visible_marker() {
        // NUL byte in UTF-8 stream
        let raw = b"hello\x00world";
        let s = decode_bytes(raw, FileEncoding::Utf8).unwrap().text;
        assert!(
            s.contains("\\x00"),
            "NUL must become visible marker, got: {:?}",
            s
        );
        assert!(!s.contains('\x00'), "raw NUL must not survive");
    }

    #[test]
    fn binary_mixed_no_panic() {
        // Mix of valid UTF-8 and binary garbage — must not panic
        let raw: &[u8] = &[b'O', b'K', 0x00, 0xFF, 0xFE, b'\n', b'x'];
        let result = decode_bytes(raw, FileEncoding::Utf8);
        assert!(result.is_ok());
        let s = result.unwrap();
        assert!(s.text.contains("OK"));
        assert!(s.text.contains("\\x00"));
    }

    #[test]
    fn detect_encoding_shiftjis_from_japanese_bytes() {
        let raw: &[u8] = &[0x93, 0xFA, 0x96, 0x7B, 0x8C, 0xEA];
        assert_eq!(detect_encoding(raw), FileEncoding::ShiftJis);
    }

    fn utf16le_bytes(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
    }

    fn utf16be_bytes(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(|u| u.to_be_bytes()).collect()
    }

    #[test]
    fn detect_bomless_utf16le() {
        // Default output of many Windows tools: UTF-16LE without a BOM.
        // NULs are valid UTF-8, so `from_utf8().is_ok()` passes and the
        // file used to be misdetected as UTF-8 (N-1).
        let raw = utf16le_bytes("ERROR: disk full\n");
        assert_eq!(detect_encoding(&raw), FileEncoding::Utf16Le);
    }

    #[test]
    fn detect_bomless_utf16be() {
        let raw = utf16be_bytes("ERROR: disk full\n");
        assert_eq!(detect_encoding(&raw), FileEncoding::Utf16Be);
    }

    #[test]
    fn utf8_with_stray_nul_not_misdetected_as_utf16() {
        // A single embedded NUL must not flip a UTF-8 log to UTF-16.
        let raw = b"OK line one\x00still utf-8 text here\nsecond line\n";
        assert_eq!(detect_encoding(raw), FileEncoding::Utf8);
    }

    #[test]
    fn plain_ascii_still_utf8() {
        assert_eq!(detect_encoding(b"hello world\n"), FileEncoding::Utf8);
    }
}
