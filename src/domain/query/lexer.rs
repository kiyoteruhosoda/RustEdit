use crate::error::LogViewError;

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    // Stage keywords
    Where,
    Context,
    Before,
    After,
    Select,
    Limit,
    Sort,
    Export,

    // Sort direction keywords
    Asc,
    Desc,

    // Literal keywords
    True,
    False,
    Null,

    // Range / pattern keywords
    Between,
    And,
    Like,

    // Identifiers + literals
    Ident(String),
    Str(String),
    Int(i64),
    Decimal(f64),

    // Comparison
    Eq, // ==
    Ne, // !=
    Lt, // <
    Le, // <=
    Gt, // >
    Ge, // >=

    // Logical
    AndAnd, // &&
    OrOr,   // ||
    Bang,   // !

    // Punctuation
    LParen,
    RParen,
    Comma,
    Pipe,
    Dot,

    Eof,
}

impl Token {
    /// Human-readable name used in parser diagnostics. `{:?}` leaked Rust
    /// enum spelling (`Token::Str("x")`) into messages the user reads.
    pub fn describe(&self) -> String {
        match self {
            Token::Where => "`where`".into(),
            Token::Context => "`context`".into(),
            Token::Before => "`before`".into(),
            Token::After => "`after`".into(),
            Token::Select => "`select`".into(),
            Token::Limit => "`limit`".into(),
            Token::Sort => "`sort`".into(),
            Token::Export => "`export`".into(),
            Token::Asc => "`asc`".into(),
            Token::Desc => "`desc`".into(),
            Token::True => "`true`".into(),
            Token::False => "`false`".into(),
            Token::Null => "`null`".into(),
            Token::Between => "`between`".into(),
            Token::And => "`and`".into(),
            Token::Like => "`like`".into(),
            Token::Ident(s) => format!("identifier `{s}`"),
            Token::Str(s) => format!("string \"{s}\""),
            Token::Int(n) => format!("integer {n}"),
            Token::Decimal(d) => format!("number {d}"),
            Token::Eq => "`==`".into(),
            Token::Ne => "`!=`".into(),
            Token::Lt => "`<`".into(),
            Token::Le => "`<=`".into(),
            Token::Gt => "`>`".into(),
            Token::Ge => "`>=`".into(),
            Token::AndAnd => "`&&`".into(),
            Token::OrOr => "`||`".into(),
            Token::Bang => "`!`".into(),
            Token::LParen => "`(`".into(),
            Token::RParen => "`)`".into(),
            Token::Comma => "`,`".into(),
            Token::Pipe => "`|`".into(),
            Token::Dot => "`.`".into(),
            Token::Eof => "end of query".into(),
        }
    }
}

/// A token plus its 1-based source position.
///
/// Without this, every DSL diagnostic was reported at `line 1, column 1`
/// regardless of where the problem actually was (R-2).
#[derive(Debug, Clone, PartialEq)]
pub struct Spanned {
    pub token: Token,
    pub line: usize,
    pub column: usize,
}

/// Tracks the 1-based line / column of each source character.
struct Cursor {
    chars: Vec<char>,
    /// `line_col[i]` is the (line, column) of `chars[i]`; the extra final
    /// element describes the position just past the end (for EOF).
    line_col: Vec<(usize, usize)>,
}

impl Cursor {
    fn new(src: &str) -> Cursor {
        let chars: Vec<char> = src.chars().collect();
        let mut line_col = Vec::with_capacity(chars.len() + 1);
        let (mut line, mut col) = (1usize, 1usize);
        for &c in &chars {
            line_col.push((line, col));
            if c == '\n' {
                line += 1;
                col = 1;
            } else {
                col += 1;
            }
        }
        line_col.push((line, col));
        Cursor { chars, line_col }
    }

    fn at(&self, i: usize) -> (usize, usize) {
        self.line_col
            .get(i.min(self.line_col.len().saturating_sub(1)))
            .copied()
            .unwrap_or((1, 1))
    }
}

fn syntax_error(cursor: &Cursor, i: usize, message: impl Into<String>) -> LogViewError {
    let (line, column) = cursor.at(i);
    LogViewError::DslSyntax {
        message: message.into(),
        line,
        column,
    }
}

#[expect(clippy::too_many_lines, reason = "legacy")]
pub fn tokenize(src: &str) -> Result<Vec<Spanned>, LogViewError> {
    let cursor = Cursor::new(src);
    let chars = &cursor.chars;
    let mut out: Vec<Spanned> = Vec::new();
    let mut i = 0usize;

    let push = |out: &mut Vec<Spanned>, token: Token, at: usize| {
        let (line, column) = cursor.at(at);
        out.push(Spanned {
            token,
            line,
            column,
        });
    };

    while i < chars.len() {
        let c = chars[i];
        let start = i;
        match c {
            ws if ws.is_whitespace() => i += 1,

            '/' if i + 1 < chars.len() && chars[i + 1] == '/' => {
                // Line comment — skip to end of line
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }

            '"' | '\'' => {
                let (s, end) = read_string(&cursor, i, c)?;
                push(&mut out, Token::Str(s), start);
                i = end;
            }

            '=' if i + 1 < chars.len() && chars[i + 1] == '=' => {
                push(&mut out, Token::Eq, start);
                i += 2;
            }
            '!' if i + 1 < chars.len() && chars[i + 1] == '=' => {
                push(&mut out, Token::Ne, start);
                i += 2;
            }
            '<' if i + 1 < chars.len() && chars[i + 1] == '=' => {
                push(&mut out, Token::Le, start);
                i += 2;
            }
            '>' if i + 1 < chars.len() && chars[i + 1] == '=' => {
                push(&mut out, Token::Ge, start);
                i += 2;
            }
            '<' => {
                push(&mut out, Token::Lt, start);
                i += 1;
            }
            '>' => {
                push(&mut out, Token::Gt, start);
                i += 1;
            }

            '&' if i + 1 < chars.len() && chars[i + 1] == '&' => {
                push(&mut out, Token::AndAnd, start);
                i += 2;
            }
            '|' if i + 1 < chars.len() && chars[i + 1] == '|' => {
                push(&mut out, Token::OrOr, start);
                i += 2;
            }
            '|' => {
                push(&mut out, Token::Pipe, start);
                i += 1;
            }
            '!' => {
                push(&mut out, Token::Bang, start);
                i += 1;
            }

            '(' => {
                push(&mut out, Token::LParen, start);
                i += 1;
            }
            ')' => {
                push(&mut out, Token::RParen, start);
                i += 1;
            }
            ',' => {
                push(&mut out, Token::Comma, start);
                i += 1;
            }
            '.' => {
                push(&mut out, Token::Dot, start);
                i += 1;
            }

            '-' if i + 1 < chars.len() && chars[i + 1].is_ascii_digit() => {
                let (tok, end) = read_number(&cursor, i)?;
                push(&mut out, tok, start);
                i = end;
            }

            d if d.is_ascii_digit() => {
                let (tok, end) = read_number(&cursor, i)?;
                push(&mut out, tok, start);
                i = end;
            }

            a if a.is_alphabetic() || a == '_' => {
                let (tok, end) = read_ident(chars, i);
                push(&mut out, tok, start);
                i = end;
            }

            other => {
                return Err(syntax_error(
                    &cursor,
                    i,
                    format!("Unexpected character in DSL: {other:?}"),
                ));
            }
        }
    }

    push(&mut out, Token::Eof, chars.len());
    Ok(out)
}

/// Read a quoted string literal, expanding escape sequences.
///
/// N-20: escapes used to be passed through verbatim so that regex patterns
/// kept working, which left NO way to write a quote inside a non-regex
/// argument (`contains("\"hi\"")` searched for a literal backslash-quote).
/// Now the recognized escapes below are expanded and everything else —
/// notably regex classes such as `\d`, `\s`, `\x00` — is preserved
/// byte-for-byte, so regex patterns are unaffected.
fn read_string(
    cursor: &Cursor,
    start: usize,
    quote: char,
) -> Result<(String, usize), LogViewError> {
    let chars = &cursor.chars;
    let mut s = String::new();
    let mut i = start + 1;
    while i < chars.len() {
        let c = chars[i];
        if c == quote {
            return Ok((s, i + 1));
        }
        if c == '\\' && i + 1 < chars.len() {
            let n = chars[i + 1];
            match n {
                '\\' => s.push('\\'),
                '"' => s.push('"'),
                '\'' => s.push('\''),
                'n' => s.push('\n'),
                'r' => s.push('\r'),
                't' => s.push('\t'),
                // Unknown escape: keep both characters so regex syntax
                // (`\d`, `\w`, `\x00`, …) survives untouched.
                other => {
                    s.push('\\');
                    s.push(other);
                }
            }
            i += 2;
            continue;
        }
        s.push(c);
        i += 1;
    }
    Err(syntax_error(cursor, start, "Unterminated string literal"))
}

fn read_number(cursor: &Cursor, start: usize) -> Result<(Token, usize), LogViewError> {
    let chars = &cursor.chars;
    let mut i = start;
    if chars[i] == '-' {
        i += 1;
    }
    let int_start = i;
    while i < chars.len() && chars[i].is_ascii_digit() {
        i += 1;
    }

    let is_decimal =
        i < chars.len() && chars[i] == '.' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit();
    if is_decimal {
        i += 1;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
    }

    let lit: String = chars[start..i].iter().collect();
    if int_start == i {
        return Err(syntax_error(
            cursor,
            start,
            format!("Invalid number near {lit:?}"),
        ));
    }
    if is_decimal {
        let v: f64 = lit
            .parse()
            .map_err(|_| syntax_error(cursor, start, format!("Invalid decimal: {lit}")))?;
        Ok((Token::Decimal(v), i))
    } else {
        let v: i64 = lit
            .parse()
            .map_err(|_| syntax_error(cursor, start, format!("Invalid integer: {lit}")))?;
        Ok((Token::Int(v), i))
    }
}

fn read_ident(chars: &[char], start: usize) -> (Token, usize) {
    let mut i = start;
    while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
        i += 1;
    }
    let s: String = chars[start..i].iter().collect();
    let tok = match s.to_ascii_lowercase().as_str() {
        "where" => Token::Where,
        "context" => Token::Context,
        "before" => Token::Before,
        "after" => Token::After,
        "select" => Token::Select,
        "limit" => Token::Limit,
        "sort" => Token::Sort,
        "export" => Token::Export,
        "asc" => Token::Asc,
        "desc" => Token::Desc,
        "true" => Token::True,
        "false" => Token::False,
        "null" => Token::Null,
        "between" => Token::Between,
        // `and` is the BETWEEN-clause separator. Logical AND keeps using
        // `&&` (Token::AndAnd), so this keyword is unambiguous.
        "and" => Token::And,
        "like" => Token::Like,
        _ => Token::Ident(s),
    };
    (tok, i)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(src: &str) -> Vec<Token> {
        tokenize(src)
            .unwrap()
            .into_iter()
            .map(|s| s.token)
            .collect()
    }

    #[test]
    fn basic_pipeline_tokens() {
        let toks = t("where raw.contains(\"ERROR\")");
        assert_eq!(toks[0], Token::Where);
        assert_eq!(toks[1], Token::Ident("raw".into()));
        assert_eq!(toks[2], Token::Dot);
        assert_eq!(toks[3], Token::Ident("contains".into()));
        assert_eq!(toks[4], Token::LParen);
        assert_eq!(toks[5], Token::Str("ERROR".into()));
    }

    #[test]
    fn comparison_operators() {
        let toks = t("== != >= <= > <");
        assert_eq!(toks[0], Token::Eq);
        assert_eq!(toks[1], Token::Ne);
        assert_eq!(toks[2], Token::Ge);
        assert_eq!(toks[3], Token::Le);
        assert_eq!(toks[4], Token::Gt);
        assert_eq!(toks[5], Token::Lt);
    }

    #[test]
    fn logical_operators() {
        let toks = t("&& || !");
        assert_eq!(toks[0], Token::AndAnd);
        assert_eq!(toks[1], Token::OrOr);
        assert_eq!(toks[2], Token::Bang);
    }

    #[test]
    fn pipe_separator() {
        let toks = t("where x == 1 | limit 10");
        assert!(toks.contains(&Token::Pipe));
        assert!(toks.contains(&Token::Limit));
    }

    #[test]
    fn integer_decimal_negative() {
        let toks = t("1 1.5 -2 -2.5");
        assert_eq!(toks[0], Token::Int(1));
        assert_eq!(toks[1], Token::Decimal(1.5));
        assert_eq!(toks[2], Token::Int(-2));
        assert_eq!(toks[3], Token::Decimal(-2.5));
    }

    #[test]
    fn keywords_case_insensitive() {
        let toks = t("WHERE Select LIMIT Sort EXPORT Asc DESC");
        assert_eq!(toks[0], Token::Where);
        assert_eq!(toks[1], Token::Select);
        assert_eq!(toks[2], Token::Limit);
        assert_eq!(toks[3], Token::Sort);
        assert_eq!(toks[4], Token::Export);
        assert_eq!(toks[5], Token::Asc);
        assert_eq!(toks[6], Token::Desc);
    }

    #[test]
    fn line_comment_skipped() {
        let toks = t("// drop me\nwhere x == 1");
        assert_eq!(toks[0], Token::Where);
    }

    #[test]
    fn unknown_escape_is_preserved_for_regex() {
        // `\x`, `\d`, `\s` … are regex syntax, not string escapes: they must
        // reach the regex engine untouched.
        assert_eq!(t("\"\\x00\"")[0], Token::Str("\\x00".into()));
        assert_eq!(t("\"\\d+\"")[0], Token::Str("\\d+".into()));
    }

    #[test]
    fn quote_escape_is_expanded() {
        // N-20: the only way to search for a quoted substring.
        assert_eq!(t("\"\\\"hi\\\"\"")[0], Token::Str("\"hi\"".into()));
        assert_eq!(t("'it\\'s'")[0], Token::Str("it's".into()));
    }

    #[test]
    fn control_escapes_are_expanded() {
        assert_eq!(t("\"a\\tb\\nc\\rd\"")[0], Token::Str("a\tb\nc\rd".into()));
    }

    #[test]
    fn backslash_escape_collapses_to_one() {
        assert_eq!(t("\"C:\\\\tmp\"")[0], Token::Str("C:\\tmp".into()));
    }

    #[test]
    fn unterminated_string_errors_at_the_opening_quote() {
        let err = tokenize("where raw.contains(\"oops").unwrap_err();
        match err {
            LogViewError::DslSyntax { line, column, .. } => {
                assert_eq!((line, column), (1, 20));
            }
            other => panic!("expected DslSyntax, got {other:?}"),
        }
    }

    #[test]
    fn positions_track_lines_and_columns() {
        let toks = tokenize("where x == 1\n| limit 10").unwrap();
        let limit = toks.iter().find(|s| s.token == Token::Limit).unwrap();
        assert_eq!((limit.line, limit.column), (2, 3));
    }
}
