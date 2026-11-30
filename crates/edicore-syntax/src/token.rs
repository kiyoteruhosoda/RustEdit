//! Tokens and their style mapping (spec §9.3).

use std::collections::HashMap;
use std::ops::Range;

use edicore_render::sources::HighlightMap;
use edicore_render::{FontWeight, Rgba, TextStyle};

/// Kind of a syntax token.
///
/// The render side (`edicore-render`) does not know about kinds. They are converted to a
/// `TextStyle` here before being handed over (P4: the renderer does not know what a decoration
/// means).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, PartialOrd, Ord)]
pub enum TokenKind {
    Keyword,
    Type,
    Function,
    Variable,
    String,
    Number,
    Comment,
    Operator,
    Punctuation,
    /// Log severity (ERROR / WARN and so on)
    LogLevelError,
    LogLevelWarn,
    LogLevelInfo,
    /// Timestamp
    Timestamp,
}

/// A single token. Its position is held as **logical line number + byte range within the line**.
///
/// Rendering is done per display row (after wrapping), but wrapping can change with edits.
/// Holding logical lines means the highlight result need not be rebuilt when wrap settings change.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Token {
    pub line: u32,
    pub bytes: Range<u32>,
    pub kind: TokenKind,
}

/// Mapping from token kind → render style (spec §9.3).
#[derive(Clone, Debug)]
pub struct TokenTheme {
    styles: HashMap<TokenKind, TextStyle>,
}

impl TokenTheme {
    #[must_use]
    pub fn new() -> TokenTheme {
        TokenTheme {
            styles: HashMap::new(),
        }
    }

    pub fn set(&mut self, kind: TokenKind, style: TextStyle) {
        self.styles.insert(kind, style);
    }

    #[must_use]
    pub fn style(&self, kind: TokenKind) -> Option<TextStyle> {
        self.styles.get(&kind).copied()
    }

    /// Converts a token list into a `HighlightMap` (line number → byte range before column
    /// conversion).
    #[must_use]
    pub fn to_highlight_map(&self, tokens: &[Token]) -> HighlightMap {
        let mut map = HighlightMap::new();
        for t in tokens {
            let Some(style) = self.style(t.kind) else {
                continue;
            };
            if t.bytes.start >= t.bytes.end {
                continue;
            }
            map.entry(t.line)
                .or_default()
                .push((t.bytes.clone(), style));
        }
        map
    }
}

impl Default for TokenTheme {
    /// Default color scheme for light backgrounds.
    fn default() -> TokenTheme {
        let fg = |r, g, b| TextStyle {
            fg: Some(Rgba::rgb(r, g, b)),
            ..TextStyle::default()
        };
        let bold = |r, g, b| TextStyle {
            fg: Some(Rgba::rgb(r, g, b)),
            weight: FontWeight::Bold,
            ..TextStyle::default()
        };
        let mut theme = TokenTheme::new();
        theme.set(TokenKind::Keyword, bold(0, 0, 200));
        theme.set(TokenKind::Type, fg(0, 128, 128));
        theme.set(TokenKind::Function, fg(96, 64, 160));
        theme.set(TokenKind::Variable, fg(0, 0, 0));
        theme.set(TokenKind::String, fg(163, 21, 21));
        theme.set(TokenKind::Number, fg(9, 134, 88));
        theme.set(
            TokenKind::Comment,
            TextStyle {
                fg: Some(Rgba::rgb(0, 128, 0)),
                italic: true,
                ..TextStyle::default()
            },
        );
        theme.set(TokenKind::Operator, fg(64, 64, 64));
        theme.set(TokenKind::Punctuation, fg(96, 96, 96));
        theme.set(TokenKind::LogLevelError, bold(200, 0, 0));
        theme.set(TokenKind::LogLevelWarn, bold(200, 120, 0));
        theme.set(TokenKind::LogLevelInfo, fg(0, 100, 180));
        theme.set(TokenKind::Timestamp, fg(120, 120, 120));
        theme
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_group_by_line() {
        let theme = TokenTheme::default();
        let map = theme.to_highlight_map(&[
            Token {
                line: 0,
                bytes: 0..3,
                kind: TokenKind::Keyword,
            },
            Token {
                line: 0,
                bytes: 4..7,
                kind: TokenKind::Number,
            },
            Token {
                line: 2,
                bytes: 0..2,
                kind: TokenKind::Comment,
            },
        ]);
        assert_eq!(map.get(&0).map(Vec::len), Some(2));
        assert_eq!(map.get(&2).map(Vec::len), Some(1));
        assert!(!map.contains_key(&1));
    }

    #[test]
    fn empty_and_unstyled_tokens_are_dropped() {
        let mut theme = TokenTheme::new();
        theme.set(TokenKind::Keyword, TextStyle::default());
        let map = theme.to_highlight_map(&[
            // No style defined → drop
            Token {
                line: 0,
                bytes: 0..3,
                kind: TokenKind::Number,
            },
            // Zero width → drop
            Token {
                line: 0,
                bytes: 3..3,
                kind: TokenKind::Keyword,
            },
        ]);
        assert!(map.is_empty());
    }
}
