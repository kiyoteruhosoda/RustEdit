//! Word boundaries (spec §12 M4).
//!
//! Using `unicode-segmentation`'s word boundaries as is makes the editor feel off from
//! common practice for Japanese, e.g. it does not stop at "the break between kanji and
//! hiragana". Here we adopt a simple rule that treats a **change of character class** as a
//! boundary (close to the behavior of Sakura Editor / Notepad and the like).
//!
//! - 6 classes: whitespace / word characters (alphanumerics, underscore) / symbols /
//!   hiragana / katakana / kanji
//! - A run of the same class is one word
//! - Whitespace is skipped when moving forward

/// Character class.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Class {
    Space,
    Word,
    Symbol,
    Hiragana,
    Katakana,
    Han,
}

fn class_of(ch: char) -> Class {
    if ch.is_whitespace() {
        return Class::Space;
    }
    match ch {
        'ぁ'..='ゖ' | 'ゝ' | 'ゞ' | 'ー' => Class::Hiragana,
        'ァ'..='ヺ' | 'ヽ' | 'ヾ' | 'ｦ'..='ﾟ' => Class::Katakana,
        '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}' | '々' | '〆' => Class::Han,
        _ if ch.is_alphanumeric() || ch == '_' => Class::Word,
        _ => Class::Symbol,
    }
}

/// The first word boundary after `from` (byte position). `text.len()` at end of line.
#[must_use]
pub fn next_word_boundary(text: &str, from: usize) -> usize {
    let from = clamp_boundary(text, from);
    let mut iter = text[from..].char_indices().peekable();
    let Some((_, first)) = iter.next() else {
        return text.len();
    };
    let mut class = class_of(first);
    let mut at = from + first.len_utf8();

    // Advance while the same class continues
    while let Some(&(rel, ch)) = iter.peek() {
        let c = class_of(ch);
        if c != class {
            // If we started on whitespace, do not skip the following word; make it the boundary
            if class == Class::Space {
                class = c;
                at = from + rel + ch.len_utf8();
                iter.next();
                continue;
            }
            break;
        }
        at = from + rel + ch.len_utf8();
        iter.next();
    }
    at.min(text.len())
}

/// The first word boundary before `from` (byte position). 0 at start of line.
#[must_use]
pub fn prev_word_boundary(text: &str, from: usize) -> usize {
    let from = clamp_boundary(text, from);
    if from == 0 {
        return 0;
    }
    let head = &text[..from];
    let mut chars: Vec<(usize, char)> = head.char_indices().collect();
    // Skip the whitespace just before
    while let Some(&(_, ch)) = chars.last() {
        if class_of(ch) == Class::Space {
            chars.pop();
        } else {
            break;
        }
    }
    let Some(&(_, last)) = chars.last() else {
        return 0;
    };
    let class = class_of(last);
    let mut at = 0usize;
    while let Some(&(b, ch)) = chars.last() {
        if class_of(ch) == class {
            at = b;
            chars.pop();
        } else {
            break;
        }
    }
    at
}

/// The range of the word containing `at` (double-click selection).
#[must_use]
pub fn word_range_at(text: &str, at: usize) -> (usize, usize) {
    let at = clamp_boundary(text, at);
    if text.is_empty() {
        return (0, 0);
    }
    // If `at` is at end of line, pick the word of the preceding character
    let probe = if at >= text.len() {
        text[..at].char_indices().next_back().map_or(0, |(b, _)| b)
    } else {
        at
    };
    let Some(ch) = text[probe..].chars().next() else {
        return (at, at);
    };
    let class = class_of(ch);

    let mut start = probe;
    for (b, c) in text[..probe].char_indices().rev() {
        if class_of(c) != class {
            break;
        }
        start = b;
    }
    let mut end = probe;
    for (b, c) in text[probe..].char_indices() {
        if class_of(c) != class {
            break;
        }
        end = probe + b + c.len_utf8();
    }
    (start, end)
}

fn clamp_boundary(text: &str, mut byte: usize) -> usize {
    byte = byte.min(text.len());
    while byte > 0 && !text.is_char_boundary(byte) {
        byte -= 1;
    }
    byte
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_word_navigation() {
        let t = "let mut x = 1;";
        assert_eq!(next_word_boundary(t, 0), 3); // "let"
        assert_eq!(next_word_boundary(t, 3), 7); // " mut"
        assert_eq!(prev_word_boundary(t, 7), 4); // start of "mut"
        assert_eq!(prev_word_boundary(t, 3), 0);
        assert_eq!(prev_word_boundary(t, 0), 0);
        assert_eq!(next_word_boundary(t, t.len()), t.len());
    }

    #[test]
    fn japanese_class_changes_are_boundaries() {
        // Stops at the breaks between kanji / hiragana / katakana
        let t = "日本語のテキスト";
        assert_eq!(next_word_boundary(t, 0), "日本語".len());
        assert_eq!(next_word_boundary(t, "日本語".len()), "日本語の".len());
        assert_eq!(
            next_word_boundary(t, "日本語の".len()),
            "日本語のテキスト".len()
        );
        assert_eq!(prev_word_boundary(t, t.len()), "日本語の".len());
    }

    #[test]
    fn double_click_selects_the_word_under_cursor() {
        let t = "foo bar_baz 日本語";
        assert_eq!(word_range_at(t, 0), (0, 3));
        assert_eq!(word_range_at(t, 2), (0, 3));
        assert_eq!(word_range_at(t, 4), (4, 11)); // bar_baz (_ is a word character)
        assert_eq!(word_range_at(t, 12), (12, t.len()));
        // On whitespace, the run of whitespace is selected
        assert_eq!(word_range_at(t, 3), (3, 4));
    }

    #[test]
    fn boundaries_never_split_characters() {
        let t = "aあ漢🎉";
        for at in 0..=t.len() {
            let n = next_word_boundary(t, at);
            let p = prev_word_boundary(t, at);
            assert!(t.is_char_boundary(n), "next {at} → {n}");
            assert!(t.is_char_boundary(p), "prev {at} → {p}");
            let (s, e) = word_range_at(t, at);
            assert!(t.is_char_boundary(s) && t.is_char_boundary(e));
        }
    }

    #[test]
    fn empty_text_is_handled() {
        assert_eq!(next_word_boundary("", 0), 0);
        assert_eq!(prev_word_boundary("", 0), 0);
        assert_eq!(word_range_at("", 0), (0, 0));
    }
}
