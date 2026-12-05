//! Syntax parser abstraction and implementations (spec §9.3 / §13 #1 / E-5).
//!
//! # Why a trait (decision of spec §13 #1)
//!
//! The highlighting approach is not a binary choice of "tree-sitter or regular expressions";
//! **the right one depends on the target**.
//!
//! - Source code: needs nesting and context, so tree-sitter suits it.
//!   Each grammar lives in its own crate, so the `Language` and query are supplied by the user.
//! - Logs: each line is independent, and all that is needed are tokens such as severity,
//!   timestamps, and quotes. A syntax tree is pointless; a per-line scan is faster and simpler.
//!
//! So [`SyntaxParser`] is the boundary, and both run on the same asynchronous worker.

use crate::token::{Token, TokenKind};

/// Syntax parser (spec §9.3).
///
/// Called on the worker thread, so it must be `Send`. An implementation may keep the previous
/// parse result internally (such as a tree-sitter `Tree`).
pub trait SyntaxParser: Send {
    /// Parses the whole text and returns a token list.
    ///
    /// The result is in **logical line number + byte range within the line**, so it does not
    /// have to be rebuilt when the wrap settings change.
    fn parse(&mut self, text: &str) -> Vec<Token>;
}

/// Tokenizer for logs.
///
/// Scans each line independently. It builds no syntax tree, so even 100,000 lines take
/// a single pass, and nothing is lost when a partial result is thrown away.
#[derive(Default)]
pub struct LogTokenizer {
    _private: (),
}

impl LogTokenizer {
    #[must_use]
    pub fn new() -> LogTokenizer {
        LogTokenizer::default()
    }

    /// Tokenizes one line.
    #[expect(clippy::excessive_nesting, reason = "legacy")]
    fn tokenize_line(line_no: u32, text: &str, out: &mut Vec<Token>) {
        let bytes = text.as_bytes();
        let mut i = 0usize;

        // Timestamp at the start of the line (a leading part of only digits, symbols, and spaces)
        if let Some(end) = timestamp_end(text) {
            out.push(Token {
                line: line_no,
                bytes: 0..u32::try_from(end).unwrap_or(0),
                kind: TokenKind::Timestamp,
            });
            i = end;
        }

        while i < bytes.len() {
            let ch = bytes[i];
            // Quoted string (escapes taken into account)
            if ch == b'"' || ch == b'\'' {
                let quote = ch;
                let start = i;
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(bytes.len());
                        continue;
                    }
                    if bytes[i] == quote {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                out.push(Token {
                    line: line_no,
                    bytes: u32::try_from(start).unwrap_or(0)..u32::try_from(i).unwrap_or(0),
                    kind: TokenKind::String,
                });
                continue;
            }

            // Word (alphanumerics and underscores)
            if ch.is_ascii_alphanumeric() || ch == b'_' {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let word = &text[start..i];
                let kind = if word.bytes().all(|b| b.is_ascii_digit()) {
                    TokenKind::Number
                } else if let Some(k) = log_level_kind(word) {
                    k
                } else {
                    i = advance_utf8(text, i);
                    continue;
                };
                out.push(Token {
                    line: line_no,
                    bytes: u32::try_from(start).unwrap_or(0)..u32::try_from(i).unwrap_or(0),
                    kind,
                });
                continue;
            }

            i = advance_utf8(text, i + 1);
        }
    }
}

impl SyntaxParser for LogTokenizer {
    fn parse(&mut self, text: &str) -> Vec<Token> {
        let mut out = Vec::new();
        for (line_no, line) in text.split_inclusive('\n').enumerate() {
            let line = line.strip_suffix('\n').unwrap_or(line);
            let line = line.strip_suffix('\r').unwrap_or(line);
            LogTokenizer::tokenize_line(u32::try_from(line_no).unwrap_or(0), line, &mut out);
        }
        out
    }
}

/// Log severity words. Only upper case is matched, so "error" in the message body is not picked up.
fn log_level_kind(word: &str) -> Option<TokenKind> {
    match word {
        "ERROR" | "FATAL" | "CRITICAL" | "SEVERE" => Some(TokenKind::LogLevelError),
        "WARN" | "WARNING" => Some(TokenKind::LogLevelWarn),
        "INFO" | "DEBUG" | "TRACE" | "NOTICE" => Some(TokenKind::LogLevelInfo),
        _ => None,
    }
}

/// End of what looks like a timestamp at the start of the line. `None` if not found.
///
/// Takes the leading part that "starts with a digit and continues only with digits, `-`, `/`,
/// `:`, `.`, `+`, spaces, `T`, and `Z`". Picks up both ISO 8601 and the
/// `2026/04/01 12:00:00.123` form.
fn timestamp_end(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let mut i = 0usize;
    let mut digits = 0usize;
    let mut separators = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'0'..=b'9' => digits += 1,
            b'-' | b'/' | b':' | b'.' | b'+' | b'T' | b'Z' => separators += 1,
            b' ' => {
                // If what follows the space is not a digit, the timestamp ends there
                if !bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                    break;
                }
                separators += 1;
            }
            _ => break,
        }
        i += 1;
    }
    // Must have the minimum length and separators of a date or time
    (digits >= 6 && separators >= 2).then_some(i)
}

/// Advances to a char boundary (does not split a multi-byte character).
fn advance_utf8(text: &str, mut i: usize) -> usize {
    i = i.min(text.len());
    while i < text.len() && !text.is_char_boundary(i) {
        i += 1;
    }
    i
}

#[cfg(feature = "tree-sitter")]
pub use tree_sitter_impl::TreeSitterParser;

/// Incremental syntax parsing with tree-sitter (spec §9.3).
#[cfg(feature = "tree-sitter")]
mod tree_sitter_impl {
    use std::collections::HashMap;

    use tree_sitter::{InputEdit, Language, Parser, Query, QueryCursor, StreamingIterator, Tree};

    use super::{SyntaxParser, Token, TokenKind};

    /// The tree-sitter parser.
    ///
    /// Keeps the previous `Tree` and passes it to the next parse. tree-sitter rebuilds only the
    /// subtrees that changed, so parsing a one-line edit becomes nearly independent of the
    /// document size.
    ///
    /// The position fix-up via `Tree::edit` can be applied immediately from the UI thread with
    /// [`TreeSitterParser::apply_edit`]. By "fixing up only the positions in the old tree"
    /// without waiting for the parse to finish, highlight positions do not drift far even when
    /// the worker falls behind.
    pub struct TreeSitterParser {
        parser: Parser,
        tree: Option<Tree>,
        query: Query,
        /// Query capture name → token kind
        capture_kinds: HashMap<u32, TokenKind>,
    }

    impl TreeSitterParser {
        /// Creates a parser from a grammar and a highlight query.
        ///
        /// Query capture names follow tree-sitter conventions (`@keyword`,
        /// `@string`, `@comment`, and so on).
        pub fn new(language: &Language, highlight_query: &str) -> Result<TreeSitterParser, String> {
            let mut parser = Parser::new();
            parser
                .set_language(language)
                .map_err(|e| format!("文法の設定に失敗しました: {e}"))?;
            let query = Query::new(language, highlight_query)
                .map_err(|e| format!("ハイライトクエリが不正です: {e}"))?;

            let mut capture_kinds = HashMap::new();
            for (index, name) in query.capture_names().iter().enumerate() {
                if let Some(kind) = kind_of_capture(name) {
                    capture_kinds.insert(u32::try_from(index).unwrap_or(0), kind);
                }
            }
            Ok(TreeSitterParser {
                parser,
                tree: None,
                query,
                capture_kinds,
            })
        }

        /// Applies the position fix-up for an edit immediately (spec §9.3 / E-5).
        ///
        /// May be called from the UI thread. O(log n); no parsing is done.
        pub fn apply_edit(&mut self, edit: &InputEdit) {
            if let Some(tree) = self.tree.as_mut() {
                tree.edit(edit);
            }
        }

        /// Discards the kept tree (when the document is replaced).
        pub fn reset(&mut self) {
            self.tree = None;
        }
    }

    impl SyntaxParser for TreeSitterParser {
        #[expect(clippy::excessive_nesting, reason = "legacy")]
        fn parse(&mut self, text: &str) -> Vec<Token> {
            let Some(tree) = self.parser.parse(text, self.tree.as_ref()) else {
                return Vec::new();
            };
            let mut out = Vec::new();
            let mut cursor = QueryCursor::new();
            let mut matches = cursor.matches(&self.query, tree.root_node(), text.as_bytes());
            while let Some(m) = matches.next() {
                for cap in m.captures {
                    let Some(&kind) = self.capture_kinds.get(&cap.index) else {
                        continue;
                    };
                    let start = cap.node.start_position();
                    let end = cap.node.end_position();
                    // A capture spanning lines is split per line
                    // (Decoration::Span cannot span lines. spec §6.3)
                    if start.row == end.row {
                        out.push(Token {
                            line: u32::try_from(start.row).unwrap_or(0),
                            bytes: u32::try_from(start.column).unwrap_or(0)
                                ..u32::try_from(end.column).unwrap_or(0),
                            kind,
                        });
                    } else {
                        push_multiline(
                            &mut out,
                            text,
                            start.row,
                            start.column,
                            end.row,
                            end.column,
                            kind,
                        );
                    }
                }
            }
            self.tree = Some(tree);
            out
        }
    }

    /// Splits a capture spanning several lines into per-line `Token`s.
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    fn push_multiline(
        out: &mut Vec<Token>,
        text: &str,
        start_row: usize,
        start_col: usize,
        end_row: usize,
        end_col: usize,
        kind: TokenKind,
    ) {
        for (row, line) in text.split('\n').enumerate().skip(start_row) {
            if row > end_row {
                break;
            }
            let line_len = u32::try_from(line.trim_end_matches('\r').len()).unwrap_or(0);
            let s = if row == start_row {
                u32::try_from(start_col).unwrap_or(0)
            } else {
                0
            };
            let e = if row == end_row {
                u32::try_from(end_col).unwrap_or(0)
            } else {
                line_len
            };
            if s < e {
                out.push(Token {
                    line: u32::try_from(row).unwrap_or(0),
                    bytes: s..e,
                    kind,
                });
            }
        }
    }

    /// tree-sitter capture name → token kind.
    fn kind_of_capture(name: &str) -> Option<TokenKind> {
        // Subcategories like "keyword.control" are decided by their first element
        let head = name.split('.').next().unwrap_or(name);
        match head {
            "keyword" => Some(TokenKind::Keyword),
            "type" | "constructor" => Some(TokenKind::Type),
            "function" | "method" => Some(TokenKind::Function),
            "variable" | "property" | "parameter" => Some(TokenKind::Variable),
            "string" | "character" => Some(TokenKind::String),
            "number" | "constant" => Some(TokenKind::Number),
            "comment" => Some(TokenKind::Comment),
            "operator" => Some(TokenKind::Operator),
            "punctuation" => Some(TokenKind::Punctuation),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<(u32, TokenKind, String)> {
        let mut p = LogTokenizer::new();
        let lines: Vec<&str> = text.split('\n').collect();
        p.parse(text)
            .into_iter()
            .map(|t| {
                let line = lines.get(t.line as usize).copied().unwrap_or("");
                let s = &line[t.bytes.start as usize..t.bytes.end as usize];
                (t.line, t.kind, s.to_owned())
            })
            .collect()
    }

    #[test]
    fn recognises_timestamp_and_level() {
        let got = kinds("2026-04-01 12:00:00 ERROR boom\n");
        assert_eq!(got[0].1, TokenKind::Timestamp);
        assert_eq!(got[0].2, "2026-04-01 12:00:00");
        assert!(got
            .iter()
            .any(|(_, k, s)| *k == TokenKind::LogLevelError && s == "ERROR"));
    }

    #[test]
    fn quoted_strings_span_escapes() {
        let got = kinds(r#"msg="a \" b" x"#);
        let s: Vec<&String> = got
            .iter()
            .filter(|(_, k, _)| *k == TokenKind::String)
            .map(|(_, _, s)| s)
            .collect();
        assert_eq!(s, vec![r#""a \" b""#]);
    }

    #[test]
    fn lowercase_level_words_are_not_highlighted() {
        // Do not mistake "error" in the message body for a severity
        let got = kinds("an error occurred\n");
        assert!(!got.iter().any(|(_, k, _)| *k == TokenKind::LogLevelError));
    }

    #[test]
    fn line_numbers_follow_logical_lines() {
        let got = kinds("a\nWARN b\nc\n");
        assert!(got
            .iter()
            .any(|(line, k, _)| *line == 1 && *k == TokenKind::LogLevelWarn));
    }

    #[test]
    fn multibyte_text_does_not_split_characters() {
        let mut p = LogTokenizer::new();
        let text = "2026-04-01 10:00:00 INFO 日本語のログ🎉です\n";
        let tokens = p.parse(text);
        let line = text.trim_end_matches('\n');
        for t in tokens {
            assert!(line.is_char_boundary(t.bytes.start as usize));
            assert!(line.is_char_boundary(t.bytes.end as usize));
        }
    }

    #[test]
    fn plain_text_without_timestamp_is_left_alone() {
        assert!(timestamp_end("hello world").is_none());
        assert!(timestamp_end("12 apples").is_none(), "too few digits");
        assert!(timestamp_end("2026-04-01T09:00:00Z").is_some());
    }

    #[test]
    fn crlf_lines_are_handled() {
        let got = kinds("WARN a\r\nERROR b\r\n");
        assert!(got
            .iter()
            .any(|(l, k, _)| *l == 0 && *k == TokenKind::LogLevelWarn));
        assert!(got
            .iter()
            .any(|(l, k, _)| *l == 1 && *k == TokenKind::LogLevelError));
    }
}
