//! Kinds of line break (spec §4.3).
//!
//! The set of line breaks recognized here is made to **exactly match** the line splitting
//! rules of `ropey`, which `Document` uses. If the two drift apart, the line count (`len_lines`)
//! and line break detection disagree, causing missed mixed warnings and shifted line numbers.
//!
//! `ropey` (default feature `unicode_lines`) treats the following 8 kinds as line boundaries.
//!
//! | Kind | Code | Notes |
//! |---|---|---|
//! | `Lf` | U+000A | |
//! | `Crlf` | U+000D U+000A | CR and LF, two chars forming one line break |
//! | `Cr` | U+000D | Only when not followed by LF |
//! | `Vt` | U+000B | Vertical tab |
//! | `Ff` | U+000C | Form feed |
//! | `Nel` | U+0085 | NEXT LINE |
//! | `Ls` | U+2028 | LINE SEPARATOR |
//! | `Ps` | U+2029 | PARAGRAPH SEPARATOR |

/// Kind of a single line break (spec §4.3).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub enum LineBreak {
    Lf,
    Crlf,
    Cr,
    Vt,
    Ff,
    Nel,
    Ls,
    Ps,
}

/// All recognized kinds of line break. Used to fix the counting order of `detect`.
pub(crate) const ALL_LINE_BREAKS: [LineBreak; 8] = [
    LineBreak::Crlf,
    LineBreak::Lf,
    LineBreak::Cr,
    LineBreak::Vt,
    LineBreak::Ff,
    LineBreak::Nel,
    LineBreak::Ls,
    LineBreak::Ps,
];

impl LineBreak {
    /// The actual string of this line break.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            LineBreak::Lf => "\n",
            LineBreak::Crlf => "\r\n",
            LineBreak::Cr => "\r",
            LineBreak::Vt => "\u{0B}",
            LineBreak::Ff => "\u{0C}",
            LineBreak::Nel => "\u{85}",
            LineBreak::Ls => "\u{2028}",
            LineBreak::Ps => "\u{2029}",
        }
    }

    /// UTF-8 byte length.
    #[must_use]
    pub fn len_utf8(self) -> usize {
        self.as_str().len()
    }

    /// Number of chars (2 only for CRLF).
    #[must_use]
    pub fn len_chars(self) -> usize {
        match self {
            LineBreak::Crlf => 2,
            _ => 1,
        }
    }

    /// Returns the line break starting at byte position `at` in `text`. `None` if there is no
    /// line break there.
    ///
    /// Also returns `None` if `at` is not a char boundary (it would point into a line break char).
    #[must_use]
    pub fn at(text: &str, at: usize) -> Option<LineBreak> {
        let bytes = text.as_bytes();
        match *bytes.get(at)? {
            b'\n' => Some(LineBreak::Lf),
            b'\r' => {
                if bytes.get(at + 1) == Some(&b'\n') {
                    Some(LineBreak::Crlf)
                } else {
                    Some(LineBreak::Cr)
                }
            }
            0x0B => Some(LineBreak::Vt),
            0x0C => Some(LineBreak::Ff),
            // U+0085 = C2 85
            0xC2 if bytes.get(at + 1) == Some(&0x85) => Some(LineBreak::Nel),
            // U+2028 = E2 80 A8 / U+2029 = E2 80 A9
            0xE2 if bytes.get(at + 1) == Some(&0x80) => match bytes.get(at + 2) {
                Some(0xA8) => Some(LineBreak::Ls),
                Some(0xA9) => Some(LineBreak::Ps),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether `ch` by itself is a line break. CRLF comes back as `Cr`, so
    /// use [`LineBreak::at`] when scanning a string.
    #[must_use]
    pub fn of_char(ch: char) -> Option<LineBreak> {
        match ch {
            '\n' => Some(LineBreak::Lf),
            '\r' => Some(LineBreak::Cr),
            '\u{0B}' => Some(LineBreak::Vt),
            '\u{0C}' => Some(LineBreak::Ff),
            '\u{85}' => Some(LineBreak::Nel),
            '\u{2028}' => Some(LineBreak::Ls),
            '\u{2029}' => Some(LineBreak::Ps),
            _ => None,
        }
    }
}

/// Enumerates the line breaks in `text` from the start. CRLF is returned as one item.
///
/// Returns `(start byte position, kind)`. Corresponds 1:1 to `ropey`'s line split positions.
pub fn line_breaks(text: &str) -> LineBreakIter<'_> {
    LineBreakIter { text, at: 0 }
}

/// Iterator for [`line_breaks`].
pub struct LineBreakIter<'a> {
    text: &'a str,
    at: usize,
}

impl Iterator for LineBreakIter<'_> {
    type Item = (usize, LineBreak);

    fn next(&mut self) -> Option<(usize, LineBreak)> {
        while self.at < self.text.len() {
            let here = self.at;
            if let Some(br) = LineBreak::at(self.text, here) {
                self.at = here + br.len_utf8();
                return Some((here, br));
            }
            // Bytes that are not line breaks are skipped one byte at a time. A continuation byte
            // of a multi-byte char never equals the first byte of a line break (UTF-8 is
            // self-synchronizing), so there are no false positives.
            self.at = here + 1;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_each_kind() {
        assert_eq!(LineBreak::at("\n", 0), Some(LineBreak::Lf));
        assert_eq!(LineBreak::at("\r\n", 0), Some(LineBreak::Crlf));
        assert_eq!(LineBreak::at("\r", 0), Some(LineBreak::Cr));
        assert_eq!(LineBreak::at("\u{0B}", 0), Some(LineBreak::Vt));
        assert_eq!(LineBreak::at("\u{0C}", 0), Some(LineBreak::Ff));
        assert_eq!(LineBreak::at("\u{85}", 0), Some(LineBreak::Nel));
        assert_eq!(LineBreak::at("\u{2028}", 0), Some(LineBreak::Ls));
        assert_eq!(LineBreak::at("\u{2029}", 0), Some(LineBreak::Ps));
        assert_eq!(LineBreak::at("a", 0), None);
    }

    #[test]
    fn does_not_confuse_similar_prefixes() {
        // U+2027 HYPHENATION POINT = E2 80 A7 is not a line break
        assert_eq!(LineBreak::at("\u{2027}", 0), None);
        // Do not mistake the continuation byte of U+00C2 (C3 82) for NEL
        assert_eq!(LineBreak::at("Â", 0), None);
        // U+2600 (E2 98 80)
        assert_eq!(LineBreak::at("\u{2600}", 0), None);
    }

    #[test]
    fn iterates_all_breaks() {
        let text = "a\nb\r\nc\rd\u{0B}e\u{0C}f\u{85}g\u{2028}h\u{2029}i";
        let kinds: Vec<LineBreak> = line_breaks(text).map(|(_, k)| k).collect();
        assert_eq!(
            kinds,
            vec![
                LineBreak::Lf,
                LineBreak::Crlf,
                LineBreak::Cr,
                LineBreak::Vt,
                LineBreak::Ff,
                LineBreak::Nel,
                LineBreak::Ls,
                LineBreak::Ps,
            ]
        );
    }

    #[test]
    fn cr_followed_by_nel_is_two_breaks() {
        // ropey also treats CR and NEL as separate line breaks (only CRLF is 2 chars, 1 break)
        let kinds: Vec<LineBreak> = line_breaks("a\r\u{85}b").map(|(_, k)| k).collect();
        assert_eq!(kinds, vec![LineBreak::Cr, LineBreak::Nel]);
    }
}
