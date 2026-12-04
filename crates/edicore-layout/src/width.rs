//! Deciding columns (character width) (spec §3.2).
//!
//! Width decisions treat the `unicode-width` tables as **authoritative**. If the font's actual
//! glyph width differs, the render side (edicore-d2d) forces it to match via the advance
//! (spec §6.3 / §7.2).

use std::sync::Mutex;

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
    /// As the font in use draws each one: full-width for those in the set,
    /// half-width for the rest. Which font draws a character decides its
    /// width (a Latin font draws `×` narrow, a Japanese fallback font draws
    /// `※` wide), so measuring is the only way the grid agrees with the
    /// glyphs.
    Measured(&'static WideAmbiguous),
}

/// The East Asian Ambiguous characters a font draws full-width.
#[derive(PartialEq, Eq, Debug)]
pub struct WideAmbiguous {
    /// Sorted, no repeats.
    chars: Vec<char>,
}

/// Every set handed out by [`WideAmbiguous::intern`]: one per distinct set,
/// kept for the life of the program (a font change makes at most a new one).
static INTERNED: Mutex<Vec<&'static WideAmbiguous>> = Mutex::new(Vec::new());

impl WideAmbiguous {
    #[must_use]
    pub fn new(mut chars: Vec<char>) -> Self {
        chars.sort_unstable();
        chars.dedup();
        Self { chars }
    }

    #[must_use]
    pub fn contains(&self, ch: char) -> bool {
        self.chars.binary_search(&ch).is_ok()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.chars.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    /// A copy that lives as long as the program, shared with any equal set
    /// made before, so [`AmbiguousWidth`] can stay `Copy`.
    #[must_use]
    pub fn intern(self) -> &'static WideAmbiguous {
        let mut interned = INTERNED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(same) = interned.iter().find(|t| ***t == self) {
            return same;
        }
        let leaked: &'static WideAmbiguous = Box::leak(Box::new(self));
        interned.push(leaked);
        leaked
    }
}

/// Whether `ch` is East Asian Ambiguous: one column in Western use, two in
/// East Asian use.
#[must_use]
pub fn is_ambiguous(ch: char) -> bool {
    ch.width() != ch.width_cjk()
}

/// The East Asian Ambiguous characters worth measuring in a font: all of
/// them but the private use areas, which hold no standard glyphs (and are
/// counted half-width).
pub fn ambiguous_chars() -> impl Iterator<Item = char> {
    (0..=0x10_FFFF_u32)
        .filter(|&c| !matches!(c, 0xE000..=0xF8FF | 0xF_0000..=0x10_FFFF))
        .filter_map(char::from_u32)
        .filter(|&ch| is_ambiguous(ch))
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
        AmbiguousWidth::Measured(wide) => {
            if is_ambiguous(ch) && wide.contains(ch) {
                ch.width_cjk()
            } else {
                ch.width()
            }
        }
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
    fn measured_takes_each_ambiguous_character_as_the_font_draws_it() {
        // A Latin font with `×` but not `※`: a Japanese font draws `※`.
        let wide = AmbiguousWidth::Measured(WideAmbiguous::new(vec!['※']).intern());
        assert_eq!(char_columns('※', wide), 2);
        assert_eq!(char_columns('×', wide), 1);
        // Characters that are not ambiguous keep their own width.
        assert_eq!(char_columns('a', wide), 1);
        assert_eq!(char_columns('あ', wide), 2);
        assert_eq!(char_columns('\u{0301}', wide), 0);
        assert_eq!(str_columns("※a", 0, 4, wide), 3);
    }

    #[test]
    fn equal_sets_are_interned_once() {
        let a = WideAmbiguous::new(vec!['※', '○', '※']).intern();
        let b = WideAmbiguous::new(vec!['○', '※']).intern();
        assert!(std::ptr::eq(a, b));
        assert_eq!(a.len(), 2);
    }

    #[test]
    fn the_characters_to_measure_are_the_ambiguous_ones_outside_private_use() {
        let all: Vec<char> = ambiguous_chars().collect();
        // Which ones count as ambiguous is unicode-width's to say; these
        // three always have.
        for ch in ['※', '×', '°'] {
            assert!(all.contains(&ch), "{ch} should be measured");
        }
        assert!(all.iter().all(|&ch| is_ambiguous(ch)));
        assert!(!all.contains(&'a'));
        assert!(!all.contains(&'あ'));
        assert!(!all.contains(&'\u{E000}'));
        // Few enough to measure when the font changes.
        assert!(all.len() < 2000, "{}", all.len());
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
