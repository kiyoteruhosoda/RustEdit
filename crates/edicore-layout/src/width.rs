//! Deciding columns (character width) (spec §3.2).
//!
//! Width decisions treat the `unicode-width` tables as **authoritative**. If the font's actual
//! glyph width differs, the render side (edicore-d2d) forces it to match via the advance
//! (spec §6.3 / §7.2).

use unicode_width::UnicodeWidthChar;

/// How East Asian Ambiguous characters are treated (spec §3.2).
///
/// Defaults to "full-width (2 columns)". Prioritizes compatibility with Sakura Editor in
/// Japanese environments.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum AmbiguousWidth {
    #[default]
    Full,
    Half,
}

/// Column count of one character. Half-width 1, full-width 2.
///
/// - Tabs are resolved by the caller based on the column position (this function returns 1)
/// - Combining characters and zero-width characters are 0
/// - Control characters are 1 (control character visualization §9.8 draws a 1-column symbol)
#[must_use]
pub fn char_columns(ch: char, ambiguous: AmbiguousWidth) -> u32 {
    let w = match ambiguous {
        AmbiguousWidth::Full => ch.width_cjk(),
        AmbiguousWidth::Half => ch.width(),
    };
    match w {
        Some(w) => u32::try_from(w).unwrap_or(2),
        // Control characters (unicode-width returns None) count as 1 column
        None => 1,
    }
}

/// Column count of a tab = distance from the current column to the next tab stop (spec §3.2).
#[must_use]
pub fn tab_columns(current_col: u32, tab_width: u32) -> u32 {
    let tab = tab_width.max(1);
    tab - (current_col % tab)
}

/// Total column count of a string (tabs are resolved by their position from `start_col`).
#[must_use]
pub fn str_columns(text: &str, start_col: u32, tab_width: u32, ambiguous: AmbiguousWidth) -> u32 {
    let mut col = start_col;
    for ch in text.chars() {
        col += if ch == '\t' {
            tab_columns(col, tab_width)
        } else {
            char_columns(ch, ambiguous)
        };
    }
    col - start_col
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_is_one_column() {
        assert_eq!(char_columns('a', AmbiguousWidth::Full), 1);
        assert_eq!(char_columns('0', AmbiguousWidth::Full), 1);
    }

    #[test]
    fn cjk_is_two_columns() {
        assert_eq!(char_columns('あ', AmbiguousWidth::Full), 2);
        assert_eq!(char_columns('漢', AmbiguousWidth::Full), 2);
        assert_eq!(char_columns('　', AmbiguousWidth::Full), 2); // full-width space
    }

    #[test]
    fn ambiguous_follows_config() {
        // U+00D7 MULTIPLICATION SIGN is East Asian Ambiguous
        assert_eq!(char_columns('×', AmbiguousWidth::Full), 2);
        assert_eq!(char_columns('×', AmbiguousWidth::Half), 1);
    }

    #[test]
    fn combining_is_zero() {
        assert_eq!(char_columns('\u{0301}', AmbiguousWidth::Full), 0);
    }

    #[test]
    fn tab_stops() {
        assert_eq!(tab_columns(0, 4), 4);
        assert_eq!(tab_columns(1, 4), 3);
        assert_eq!(tab_columns(3, 4), 1);
        assert_eq!(tab_columns(4, 4), 4);
    }

    #[test]
    fn str_columns_with_tab() {
        assert_eq!(str_columns("a\tb", 0, 4, AmbiguousWidth::Full), 5); // a=1, tab→4, b=1
        assert_eq!(str_columns("あい", 0, 4, AmbiguousWidth::Full), 4);
    }
}
