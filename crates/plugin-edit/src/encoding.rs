//! Reading and writing bytes as text. What was read comes back the same way
//! unless the user changes it, and nothing is ever dropped silently: a file
//! that does not decode cleanly says so, and text the chosen encoding cannot
//! hold refuses to save.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextEncoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    ShiftJis,
    EucJp,
}

impl TextEncoding {
    pub const ALL: [TextEncoding; 6] = [
        Self::Utf8,
        Self::Utf8Bom,
        Self::Utf16Le,
        Self::Utf16Be,
        Self::ShiftJis,
        Self::EucJp,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8 BOM",
            Self::Utf16Le => "UTF-16 LE",
            Self::Utf16Be => "UTF-16 BE",
            Self::ShiftJis => "Shift_JIS",
            Self::EucJp => "EUC-JP",
        }
    }
}

impl fmt::Display for TextEncoding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Decoded {
    pub text: String,
    pub encoding: TextEncoding,
    /// Some bytes did not decode and became U+FFFD. Saving would change them.
    pub lossy: bool,
}

/// Decode with a BOM if there is one, then UTF-8 if it is valid, then a guess.
pub fn decode(bytes: &[u8]) -> Decoded {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return decode_as(rest, TextEncoding::Utf8Bom);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_as(rest, TextEncoding::Utf16Le);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_as(rest, TextEncoding::Utf16Be);
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Decoded {
            text: text.to_string(),
            encoding: TextEncoding::Utf8,
            lossy: false,
        };
    }
    let mut detector = chardetng::EncodingDetector::new();
    detector.feed(bytes, true);
    let guess = detector.guess(Some(b"jp"), true);
    let encoding = if guess == encoding_rs::EUC_JP {
        TextEncoding::EucJp
    } else if guess == encoding_rs::SHIFT_JIS {
        TextEncoding::ShiftJis
    } else {
        // Not Japanese and not UTF-8: show it as UTF-8 and flag the damage
        // rather than pretend to support an encoding that cannot save back.
        TextEncoding::Utf8
    };
    decode_as(bytes, encoding)
}

/// Decode as `encoding`, whatever the bytes look like: what Reopen with
/// does. A BOM that belongs to that encoding is not part of the text.
pub fn decode_with(bytes: &[u8], encoding: TextEncoding) -> Decoded {
    let bom: &[u8] = match encoding {
        TextEncoding::Utf8 | TextEncoding::Utf8Bom => &[0xEF, 0xBB, 0xBF],
        TextEncoding::Utf16Le => &[0xFF, 0xFE],
        TextEncoding::Utf16Be => &[0xFE, 0xFF],
        TextEncoding::ShiftJis | TextEncoding::EucJp => &[],
    };
    let rest = if bom.is_empty() {
        bytes
    } else {
        bytes.strip_prefix(bom).unwrap_or(bytes)
    };
    decode_as(rest, encoding)
}

fn codec(encoding: TextEncoding) -> &'static encoding_rs::Encoding {
    match encoding {
        TextEncoding::Utf8 | TextEncoding::Utf8Bom => encoding_rs::UTF_8,
        TextEncoding::Utf16Le => encoding_rs::UTF_16LE,
        TextEncoding::Utf16Be => encoding_rs::UTF_16BE,
        TextEncoding::ShiftJis => encoding_rs::SHIFT_JIS,
        TextEncoding::EucJp => encoding_rs::EUC_JP,
    }
}

fn decode_as(bytes: &[u8], encoding: TextEncoding) -> Decoded {
    let (text, had_errors) = codec(encoding).decode_without_bom_handling(bytes);
    Decoded {
        text: text.into_owned(),
        encoding,
        lossy: had_errors,
    }
}

/// `text` as bytes, or the first character this encoding cannot hold.
pub fn encode(text: &str, encoding: TextEncoding) -> Result<Vec<u8>, char> {
    match encoding {
        TextEncoding::Utf8 => Ok(text.as_bytes().to_vec()),
        TextEncoding::Utf8Bom => {
            let mut out = vec![0xEF, 0xBB, 0xBF];
            out.extend_from_slice(text.as_bytes());
            Ok(out)
        }
        // encoding_rs only decodes UTF-16, so these two are written by hand.
        TextEncoding::Utf16Le => {
            let mut out = vec![0xFF, 0xFE];
            out.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
            Ok(out)
        }
        TextEncoding::Utf16Be => {
            let mut out = vec![0xFE, 0xFF];
            out.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
            Ok(out)
        }
        TextEncoding::ShiftJis | TextEncoding::EucJp => {
            let (bytes, _, had_errors) = codec(encoding).encode(text);
            if had_errors {
                let bad = text
                    .chars()
                    .find(|c| {
                        let mut buf = [0u8; 4];
                        codec(encoding).encode(c.encode_utf8(&mut buf)).2
                    })
                    .unwrap_or('\u{FFFD}');
                return Err(bad);
            }
            Ok(bytes.into_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "日本語のログ abc\r\n二行目\n";

    #[test]
    fn every_encoding_round_trips() {
        for encoding in TextEncoding::ALL {
            let bytes = encode(SAMPLE, encoding).unwrap();
            let decoded = decode_as(strip_bom(&bytes, encoding), encoding);
            assert_eq!(decoded.text, SAMPLE, "{encoding}");
            assert!(!decoded.lossy, "{encoding}");
        }
    }

    fn strip_bom(bytes: &[u8], encoding: TextEncoding) -> &[u8] {
        match encoding {
            TextEncoding::Utf8Bom => &bytes[3..],
            TextEncoding::Utf16Le | TextEncoding::Utf16Be => &bytes[2..],
            _ => bytes,
        }
    }

    #[test]
    fn detection_finds_what_was_written() {
        for encoding in TextEncoding::ALL {
            let decoded = decode(&encode(SAMPLE, encoding).unwrap());
            assert_eq!(decoded.encoding, encoding);
            assert_eq!(decoded.text, SAMPLE);
        }
    }

    #[test]
    fn reopening_forces_the_encoding_and_drops_its_bom() {
        let sjis = encode("日本語", TextEncoding::ShiftJis).unwrap();
        // Read as EUC-JP it is damaged; as Shift_JIS it is the text again.
        assert!(decode_with(&sjis, TextEncoding::EucJp).lossy);
        let back = decode_with(&sjis, TextEncoding::ShiftJis);
        assert_eq!((back.text.as_str(), back.lossy), ("日本語", false));
        let bom = encode("a", TextEncoding::Utf8Bom).unwrap();
        assert_eq!(decode_with(&bom, TextEncoding::Utf8).text, "a");
    }

    #[test]
    fn an_empty_file_is_utf8() {
        assert_eq!(decode(b"").encoding, TextEncoding::Utf8);
    }

    #[test]
    fn broken_bytes_are_flagged_not_hidden() {
        let decoded = decode_as(b"abc\xFFdef", TextEncoding::Utf8);
        assert!(decoded.lossy);
    }

    #[test]
    fn text_the_encoding_cannot_hold_is_refused() {
        assert_eq!(encode("ok😀", TextEncoding::ShiftJis), Err('😀'));
        assert!(encode("ok😀", TextEncoding::Utf8).is_ok());
    }
}
