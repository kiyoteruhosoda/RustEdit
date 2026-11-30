//! Deciding wrap positions (spec §5.2).
//!
//! Wrap positions are decided in the following order of priority.
//!
//! 1. The **word boundary** just before exceeding the column limit (`unicode-segmentation`
//!    word boundary)
//! 2. If the only word boundary is at the start of the line, force a split at the column limit
//! 3. Line-breaking rules (kinsoku): characters forbidden at line start are pushed back to the
//!    previous line, and characters forbidden at line end are sent to the next line
//!
//! Splits always happen at **grapheme cluster boundaries**. Cutting in the middle of a
//! combining character or an emoji ZWJ sequence is forbidden.

use unicode_segmentation::UnicodeSegmentation;

use crate::width::str_columns;
use crate::LayoutConfig;

/// Wrap mode (spec §5.2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WrapMode {
    /// No wrapping. 1 logical line = 1 layout row
    NoWrap,
    /// Wrap at n columns
    FixedColumn(u32),
    /// Wrap at a column count based on the viewport width
    WindowWidth,
}

/// Characters forbidden at line start: cannot be placed at the start of a line (pushed back to
/// the previous line).
fn forbidden_at_line_start(ch: char) -> bool {
    matches!(
        ch,
        '、' | '。'
            | '，'
            | '．'
            | '・'
            | '：'
            | '；'
            | '？'
            | '！'
            | 'ー'
            | '」'
            | '』'
            | '）'
            | '｝'
            | '］'
            | '〉'
            | '》'
            | '〕'
            | '…'
            | '‥'
            | '゛'
            | '゜'
            | 'ゝ'
            | 'ゞ'
            | 'ヽ'
            | 'ヾ'
            | '々'
            | ','
            | '.'
            | ':'
            | ';'
            | '!'
            | '?'
            | ')'
            | ']'
            | '}'
    )
}

/// Characters forbidden at line end: cannot be placed at the end of a line (sent to the next line).
fn forbidden_at_line_end(ch: char) -> bool {
    matches!(
        ch,
        '「' | '『' | '（' | '［' | '｛' | '〈' | '《' | '〔' | '(' | '[' | '{'
    )
}

/// Wraps the text of one logical line and returns the start byte offset of each display row.
///
/// The result always starts with `[0, ...]`. Without wrapping it is `[0]`.
/// Every boundary is at a grapheme cluster boundary.
#[must_use]
pub(crate) fn wrap_offsets(text: &str, config: &LayoutConfig) -> Vec<usize> {
    let Some(limit) = config.effective_wrap_columns() else {
        return vec![0];
    };
    if text.is_empty() {
        return vec![0];
    }

    // Word boundaries (byte offsets, ascending). None when breaking at the
    // limit: then the limit is the only candidate.
    let word_bounds: Vec<usize> = if config.word_wrap {
        text.split_word_bound_indices().map(|(i, _)| i).collect()
    } else {
        Vec::new()
    };

    let mut starts = vec![0usize];
    let mut row_start = 0usize;

    while row_start < text.len() {
        let rest = &text[row_start..];
        let mut col = 0u32;
        let mut break_at: Option<usize> = None;

        for (rel, cluster) in rest.grapheme_indices(true) {
            let abs = row_start + rel;
            let w = str_columns(cluster, col, config.tab_width, config.ambiguous);
            if col + w > limit && abs > row_start {
                // 1. Binary search for the word boundary just before exceeding the limit
                let idx = word_bounds.partition_point(|&b| b <= abs);
                let candidate = match idx.checked_sub(1).map(|i| word_bounds[i]) {
                    Some(b) if b > row_start => b,
                    // 2. The only word boundary is at the line start → force a split at the
                    // column limit
                    _ => abs,
                };
                break_at = Some(candidate);
                break;
            }
            col += w;
        }

        let Some(mut b) = break_at else {
            break; // fits up to the end of the line
        };

        // 3. Line-breaking rules (kinsoku)
        b = apply_kinsoku(text, row_start, b);

        if b <= row_start || b >= text.len() {
            break; // after the kinsoku adjustment, no split is needed
        }
        starts.push(b);
        row_start = b;
    }
    starts
}

/// Line-breaking rules (kinsoku) (spec §5.2-3). `b` is the tentative split position (a grapheme
/// boundary).
///
/// Adjustments are made **per grapheme cluster**, so that no boundary is created inside a cluster
/// when a kinsoku character is followed by a combining character or ZWJ (the boundary guarantee
/// of spec §5.2).
fn apply_kinsoku(text: &str, row_start: usize, mut b: usize) -> usize {
    // Line start rule: if the first cluster of the next line starts with a forbidden char, push
    // it back to the previous line (exceeding the limit is allowed)
    loop {
        let Some(cluster) = text[b..].graphemes(true).next() else {
            return b;
        };
        let first = cluster.chars().next().unwrap_or('\0');
        if forbidden_at_line_start(first) {
            b += cluster.len();
        } else {
            break;
        }
    }
    // Line end rule: if the last cluster of the previous line starts with a forbidden char, send
    // it to the next line
    loop {
        let Some(cluster) = text[row_start..b].graphemes(true).next_back() else {
            return b;
        };
        let first = cluster.chars().next().unwrap_or('\0');
        if forbidden_at_line_end(first) && b - cluster.len() > row_start {
            b -= cluster.len();
        } else {
            break;
        }
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::width::AmbiguousWidth;

    fn cfg(limit: u32) -> LayoutConfig {
        LayoutConfig {
            wrap: WrapMode::FixedColumn(limit),
            tab_width: 4,
            ambiguous: AmbiguousWidth::Full,
            window_columns: 80,
            word_wrap: true,
        }
    }

    #[test]
    fn no_wrap_single_row() {
        let c = LayoutConfig::default();
        assert_eq!(wrap_offsets("hello world this is long", &c), vec![0]);
    }

    #[test]
    fn short_line_not_wrapped() {
        assert_eq!(wrap_offsets("hello", &cfg(10)), vec![0]);
    }

    #[test]
    fn wraps_at_word_boundary() {
        // "hello worl|d" → wrap after the preceding word boundary "hello "
        let starts = wrap_offsets("hello world", &cfg(10));
        assert_eq!(starts, vec![0, 6]);
    }

    #[test]
    fn force_split_without_word_boundary() {
        let starts = wrap_offsets("abcdefghijkl", &cfg(4));
        assert_eq!(starts, vec![0, 4, 8]);
    }

    #[test]
    fn cjk_wraps_at_grapheme() {
        // Full-width 2 columns × 5 chars = 10 columns, limit 4 columns → every 2 chars
        let starts = wrap_offsets("あいうえお", &cfg(4));
        assert_eq!(starts, vec![0, 6, 12]);
    }

    #[test]
    fn kinsoku_line_start() {
        // Limit 4: "ああ" + "。" would put "。" at the start of the next line, so push it back
        // to the previous line
        let starts = wrap_offsets("ああ。いい", &cfg(4));
        assert_eq!(starts, vec![0, 9]); // "ああ。" (9 bytes) | "いい"
    }

    #[test]
    fn kinsoku_line_end() {
        // It would break at "aaa「", but 「 cannot be at line end, so it is sent to the next line
        let starts = wrap_offsets("aaa「いい」", &cfg(5));
        assert_eq!(starts[1], 3); // line 2 starts at 「
        assert_eq!(&"aaa「いい」"[3..6], "「");
    }

    #[test]
    fn grapheme_cluster_not_split() {
        // Do not cut an emoji ZWJ sequence (👨‍👩‍👧) in the middle
        let family = "👨\u{200D}👩\u{200D}👧";
        let text = format!("ab{family}cd");
        let starts = wrap_offsets(&text, &cfg(3));
        for &s in &starts {
            assert!(text.is_char_boundary(s));
            // No boundary inside the cluster (between 2..2+family.len())
            assert!(s <= 2 || s >= 2 + family.len());
        }
    }

    #[test]
    fn without_word_wrap_every_row_fills_to_the_limit() {
        let config = LayoutConfig {
            word_wrap: false,
            ..cfg(10)
        };
        // Word wrap would break the second row before "delta", leaving
        // three columns empty.
        let text = "alpha beta gamma delta";
        let starts = wrap_offsets(text, &config);
        assert_eq!(starts, vec![0, 10, 20]);
        // Kinsoku still keeps a closing mark off the start of a row.
        let starts = wrap_offsets("あいうえお。かき", &config);
        assert_eq!(starts, vec![0, "あいうえお。".len()]);
        // With word wrap, the break goes before the word.
        assert_eq!(wrap_offsets(text, &cfg(10)), vec![0, 10, 17]);
    }
}
