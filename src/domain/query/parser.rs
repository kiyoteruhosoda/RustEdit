use crate::error::LogViewError;

use super::ast::{
    CompOp, Condition, FieldRef, Literal, Pipeline, SortDirection, SpecialField, Stage, StringFn,
};
use super::lexer::{Spanned, Token, tokenize};

pub fn parse(src: &str) -> Result<Pipeline, LogViewError> {
    let tokens = tokenize(src)?;
    Parser::new(tokens).parse_pipeline()
}

struct Parser {
    tokens: Vec<Spanned>,
    pos: usize,
}

const EOF: Token = Token::Eof;

impl Parser {
    fn new(tokens: Vec<Spanned>) -> Self {
        Self { tokens, pos: 0 }
    }

    fn peek(&self) -> &Token {
        self.tokens.get(self.pos).map_or(&EOF, |s| &s.token)
    }

    /// 1-based (line, column) of the token the parser is looking at. Used to
    /// anchor every diagnostic to real source coordinates (R-2).
    fn here(&self) -> (usize, usize) {
        self.tokens
            .get(self.pos)
            .or_else(|| self.tokens.last())
            .map_or((1, 1), |s| (s.line, s.column))
    }

    fn err(&self, message: impl Into<String>) -> LogViewError {
        self.err_at(self.here(), message)
    }

    /// Anchor a diagnostic to a position captured BEFORE the offending token
    /// was consumed — `self.here()` has already moved on by then.
    fn err_at(&self, at: (usize, usize), message: impl Into<String>) -> LogViewError {
        LogViewError::DslSyntax {
            message: message.into(),
            line: at.0,
            column: at.1,
        }
    }

    fn advance(&mut self) -> Token {
        let t = self
            .tokens
            .get(self.pos)
            .map_or(Token::Eof, |s| s.token.clone());
        if !matches!(t, Token::Eof) {
            self.pos += 1;
        }
        t
    }

    fn expect(&mut self, t: &Token) -> Result<(), LogViewError> {
        if self.peek() == t {
            self.advance();
            return Ok(());
        }
        Err(self.err(format!(
            "Expected {}, got {}",
            t.describe(),
            self.peek().describe()
        )))
    }

    fn parse_pipeline(&mut self) -> Result<Pipeline, LogViewError> {
        let mut stages = Vec::new();
        if matches!(self.peek(), Token::Eof) {
            return Err(self.err("Empty DSL query"));
        }
        stages.push(self.parse_stage()?);
        while matches!(self.peek(), Token::Pipe) {
            self.advance();
            stages.push(self.parse_stage()?);
        }
        if !matches!(self.peek(), Token::Eof) {
            return Err(self.err(format!(
                "Unexpected {} after pipeline stage",
                self.peek().describe()
            )));
        }
        Ok(Pipeline { stages })
    }

    fn parse_stage(&mut self) -> Result<Stage, LogViewError> {
        match self.peek() {
            Token::Where => {
                self.advance();
                let cond = self.parse_or()?;
                Ok(Stage::Where(cond))
            }
            Token::Context => {
                self.advance();
                self.parse_context_args()
            }
            Token::Select => {
                self.advance();
                self.parse_select()
            }
            Token::Limit => {
                self.advance();
                let n = self.expect_non_negative_int("limit")?;
                Ok(Stage::Limit(n))
            }
            Token::Sort => {
                self.advance();
                self.parse_sort()
            }
            Token::Export => {
                self.advance();
                self.parse_export()
            }
            other => {
                let described = other.describe();
                Err(self.err(format!(
                    "Unknown stage {described} \
                     (expected where / context / select / sort / limit / export)"
                )))
            }
        }
    }

    fn parse_sort(&mut self) -> Result<Stage, LogViewError> {
        let at = self.here();
        let field = match self.advance() {
            Token::Ident(name) => name,
            other => {
                return Err(self.err_at(
                    at,
                    format!("sort expects a field name, got {}", other.describe()),
                ));
            }
        };
        let direction = match self.peek() {
            Token::Asc => {
                self.advance();
                SortDirection::Asc
            }
            Token::Desc => {
                self.advance();
                SortDirection::Desc
            }
            // Direction is optional; ascending is the default.
            _ => SortDirection::Asc,
        };
        Ok(Stage::Sort { field, direction })
    }

    fn parse_export(&mut self) -> Result<Stage, LogViewError> {
        let at = self.here();
        match self.advance() {
            Token::Str(path) if !path.trim().is_empty() => Ok(Stage::Export { path }),
            Token::Str(_) => Err(self.err_at(at, "export path must not be empty")),
            other => Err(self.err_at(
                at,
                format!("export expects a quoted path, got {}", other.describe()),
            )),
        }
    }

    fn parse_context_args(&mut self) -> Result<Stage, LogViewError> {
        // Either:
        //   context before <N>
        //   context after <N>
        //   context before <N> after <N>
        //   context <N>            (shorthand: same N for both)
        //   context                (= 0 / 0 — explicit no-op)
        let mut before: u64 = 0;
        let mut after: u64 = 0;
        let mut saw_keyword = false;

        if matches!(self.peek(), Token::Int(_)) {
            // shorthand: context N
            let n = self.expect_non_negative_int("context")?;
            return Ok(Stage::Context {
                before: n,
                after: n,
            });
        }

        loop {
            match self.peek() {
                Token::Before => {
                    self.advance();
                    before = self.expect_non_negative_int("context before")?;
                    saw_keyword = true;
                }
                Token::After => {
                    self.advance();
                    after = self.expect_non_negative_int("context after")?;
                    saw_keyword = true;
                }
                _ => break,
            }
        }

        if !saw_keyword {
            return Err(self.err("context requires `before <N>` and/or `after <N>`"));
        }
        Ok(Stage::Context { before, after })
    }

    fn parse_select(&mut self) -> Result<Stage, LogViewError> {
        let mut cols: Vec<String> = Vec::new();
        loop {
            let at = self.here();
            match self.advance() {
                Token::Ident(name) => cols.push(name),
                tok => {
                    return Err(self.err_at(
                        at,
                        format!("Expected column name in select, got {}", tok.describe()),
                    ));
                }
            }
            if matches!(self.peek(), Token::Comma) {
                self.advance();
            } else {
                break;
            }
        }
        if cols.is_empty() {
            return Err(self.err("select requires at least one column"));
        }
        Ok(Stage::Select(cols))
    }

    fn expect_non_negative_int(&mut self, ctx: &str) -> Result<u64, LogViewError> {
        let at = self.here();
        match self.advance() {
            Token::Int(n) if n >= 0 => Ok(n as u64),
            Token::Int(n) => {
                Err(self.err_at(at, format!("{ctx} expects a non-negative integer, got {n}")))
            }
            other => Err(self.err_at(
                at,
                format!("{ctx} expects an integer, got {}", other.describe()),
            )),
        }
    }

    // ── Conditions ──────────────────────────────────────────────────────────

    fn parse_or(&mut self) -> Result<Condition, LogViewError> {
        let mut left = self.parse_and()?;
        while matches!(self.peek(), Token::OrOr) {
            self.advance();
            let right = self.parse_and()?;
            left = Condition::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Condition, LogViewError> {
        let mut left = self.parse_not()?;
        while matches!(self.peek(), Token::AndAnd) {
            self.advance();
            let right = self.parse_not()?;
            left = Condition::And(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<Condition, LogViewError> {
        if matches!(self.peek(), Token::Bang) {
            self.advance();
            let inner = self.parse_not()?;
            return Ok(Condition::Not(Box::new(inner)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Condition, LogViewError> {
        if matches!(self.peek(), Token::LParen) {
            self.advance();
            let inner = self.parse_or()?;
            self.expect(&Token::RParen)?;
            return Ok(inner);
        }
        self.parse_atomic()
    }

    fn parse_atomic(&mut self) -> Result<Condition, LogViewError> {
        // <field> ('.' method '(' args? ')'
        //        | comp_op literal
        //        | between literal and literal
        //        | like string)
        let field = self.parse_field()?;

        match self.peek() {
            Token::Dot => {
                self.advance();
                let at = self.here();
                let method = match self.advance() {
                    Token::Ident(name) => name,
                    other => {
                        return Err(self.err_at(
                            at,
                            format!("Expected a method name after '.', got {}", other.describe()),
                        ));
                    }
                };
                self.expect(&Token::LParen)?;
                let cond = self.build_method_call(field, &method)?;
                self.expect(&Token::RParen)?;
                Ok(cond)
            }
            Token::Eq | Token::Ne | Token::Lt | Token::Le | Token::Gt | Token::Ge => {
                let op = match self.advance() {
                    Token::Eq => CompOp::Eq,
                    Token::Ne => CompOp::Ne,
                    Token::Lt => CompOp::Lt,
                    Token::Le => CompOp::Le,
                    Token::Gt => CompOp::Gt,
                    Token::Ge => CompOp::Ge,
                    _ => unreachable!(),
                };
                let value = self.parse_literal()?;
                // Spec §15: `userId == null` shorthand -> NullCheck.
                if matches!(value, Literal::Null) {
                    let is_null = matches!(op, CompOp::Eq);
                    return Ok(Condition::NullCheck { field, is_null });
                }
                Ok(Condition::Compare { field, op, value })
            }
            Token::Between => {
                self.advance();
                let low = self.parse_literal()?;
                self.expect(&Token::And)?;
                let high = self.parse_literal()?;
                if matches!(low, Literal::Null) || matches!(high, Literal::Null) {
                    return Err(self.err("BETWEEN bounds cannot be null"));
                }
                Ok(Condition::Between { field, low, high })
            }
            Token::Like => {
                self.advance();
                let at = self.here();
                let pattern = match self.advance() {
                    Token::Str(s) => s,
                    other => {
                        return Err(self.err_at(
                            at,
                            format!("LIKE expects a string pattern, got {}", other.describe()),
                        ));
                    }
                };
                Ok(Condition::StringCall {
                    field,
                    call: StringFn::Like(pattern),
                })
            }
            other => {
                let described = other.describe();
                Err(self.err(format!(
                    "Expected an operator, BETWEEN, LIKE, or a method call on the field, got {described}"
                )))
            }
        }
    }

    fn build_method_call(
        &mut self,
        field: FieldRef,
        method: &str,
    ) -> Result<Condition, LogViewError> {
        match method {
            "contains" => {
                let arg = self.expect_string_arg(method)?;
                Ok(Condition::StringCall {
                    field,
                    call: StringFn::Contains(arg),
                })
            }
            "startsWith" => {
                let arg = self.expect_string_arg(method)?;
                Ok(Condition::StringCall {
                    field,
                    call: StringFn::StartsWith(arg),
                })
            }
            "endsWith" => {
                let arg = self.expect_string_arg(method)?;
                Ok(Condition::StringCall {
                    field,
                    call: StringFn::EndsWith(arg),
                })
            }
            "regex" => {
                let arg = self.expect_string_arg(method)?;
                Ok(Condition::StringCall {
                    field,
                    call: StringFn::Regex(arg),
                })
            }
            "isEmpty" => Ok(Condition::StringCall {
                field,
                call: StringFn::IsEmpty,
            }),
            "isNotEmpty" => Ok(Condition::StringCall {
                field,
                call: StringFn::IsNotEmpty,
            }),
            "hasNonPrintable" => Ok(Condition::StringCall {
                field,
                call: StringFn::HasNonPrintable,
            }),
            "isNull" => Ok(Condition::NullCheck {
                field,
                is_null: true,
            }),
            "isNotNull" => Ok(Condition::NullCheck {
                field,
                is_null: false,
            }),
            other => Err(self.err(format!("Unknown method: {other}"))),
        }
    }

    fn expect_string_arg(&mut self, method: &str) -> Result<String, LogViewError> {
        let at = self.here();
        match self.advance() {
            Token::Str(s) => Ok(s),
            other => Err(self.err_at(
                at,
                format!(
                    "{method}() expects a string argument, got {}",
                    other.describe()
                ),
            )),
        }
    }

    fn parse_field(&mut self) -> Result<FieldRef, LogViewError> {
        let at = self.here();
        match self.advance() {
            Token::Ident(name) => match SpecialField::from_name(&name) {
                Some(s) => Ok(FieldRef::Special(s)),
                None => Ok(FieldRef::Named(name)),
            },
            other => Err(self.err_at(
                at,
                format!("Expected a field name, got {}", other.describe()),
            )),
        }
    }

    fn parse_literal(&mut self) -> Result<Literal, LogViewError> {
        let at = self.here();
        match self.advance() {
            Token::Str(s) => Ok(Literal::String(s)),
            Token::Int(n) => Ok(Literal::Integer(n)),
            Token::Decimal(d) => Ok(Literal::Decimal(d)),
            Token::True => Ok(Literal::Boolean(true)),
            Token::False => Ok(Literal::Boolean(false)),
            Token::Null => Ok(Literal::Null),
            other => Err(self.err_at(at, format!("Expected a literal, got {}", other.describe()))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_ok(src: &str) -> Pipeline {
        parse(src).unwrap_or_else(|e| panic!("{src} failed to parse: {e}"))
    }

    #[test]
    fn parse_basic_where() {
        let p = parse_ok("where raw.contains(\"ERROR\")");
        assert_eq!(p.stages.len(), 1);
        match &p.stages[0] {
            Stage::Where(Condition::StringCall { field, call }) => {
                assert!(matches!(field, FieldRef::Special(SpecialField::Raw)));
                assert!(matches!(call, StringFn::Contains(s) if s == "ERROR"));
            }
            other => panic!("unexpected stage: {other:?}"),
        }
    }

    #[test]
    fn parse_full_pipeline() {
        let p = parse_ok(
            "where raw.regex(\"ERROR|WARN\")\n| context before 5 after 5\n| select lineNo, raw\n| limit 100",
        );
        assert_eq!(p.stages.len(), 4);
        assert!(matches!(p.stages[0], Stage::Where(_)));
        assert!(matches!(
            p.stages[1],
            Stage::Context {
                before: 5,
                after: 5
            }
        ));
        match &p.stages[2] {
            Stage::Select(cols) => {
                assert_eq!(cols, &vec!["lineNo".to_string(), "raw".to_string()])
            }
            other => panic!("unexpected stage: {other:?}"),
        }
        assert!(matches!(p.stages[3], Stage::Limit(100)));
    }

    #[test]
    fn parse_compare_with_string_literal() {
        let p = parse_ok("where level == \"ERROR\"");
        match &p.stages[0] {
            Stage::Where(Condition::Compare { field, op, value }) => {
                assert!(matches!(field, FieldRef::Named(n) if n == "level"));
                assert_eq!(*op, CompOp::Eq);
                assert_eq!(*value, Literal::String("ERROR".into()));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn parse_logical_combination() {
        let p = parse_ok(
            "where (level == \"ERROR\" || level == \"WARN\") && message.contains(\"timeout\")",
        );
        match &p.stages[0] {
            Stage::Where(Condition::And(_, _)) => {}
            other => panic!("expected top-level AND, got {other:?}"),
        }
    }

    #[test]
    fn parse_not_operator() {
        let p = parse_ok("where !raw.contains(\"DEBUG\")");
        match &p.stages[0] {
            Stage::Where(Condition::Not(inner)) => match inner.as_ref() {
                Condition::StringCall {
                    field: FieldRef::Special(SpecialField::Raw),
                    call: StringFn::Contains(s),
                } => assert_eq!(s, "DEBUG"),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn parse_context_shorthand() {
        let p = parse_ok("where lineNo == 1 | context 5");
        assert!(matches!(
            p.stages[1],
            Stage::Context {
                before: 5,
                after: 5
            }
        ));
    }

    #[test]
    fn parse_context_after_only() {
        let p = parse_ok("where lineNo == 1 | context after 7");
        assert!(matches!(
            p.stages[1],
            Stage::Context {
                before: 0,
                after: 7
            }
        ));
    }

    #[test]
    fn parse_null_compare_becomes_nullcheck() {
        let p = parse_ok("where userId == null");
        match &p.stages[0] {
            Stage::Where(Condition::NullCheck { is_null, .. }) => {
                assert!(*is_null)
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn parse_isnull_method() {
        let p = parse_ok("where userId.isNull()");
        match &p.stages[0] {
            Stage::Where(Condition::NullCheck { is_null, .. }) => {
                assert!(*is_null)
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn parse_special_field_line_no() {
        let p = parse_ok("where lineNo >= 1000 && lineNo <= 2000");
        assert!(matches!(p.stages[0], Stage::Where(Condition::And(_, _))));
    }

    #[test]
    fn parse_decimal_literal() {
        let p = parse_ok("where elapsedMs > 1000.5");
        match &p.stages[0] {
            Stage::Where(Condition::Compare { value, .. }) => {
                assert_eq!(*value, Literal::Decimal(1000.5))
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn parse_boolean_literal() {
        let p = parse_ok("where success == false");
        match &p.stages[0] {
            Stage::Where(Condition::Compare { value, .. }) => {
                assert_eq!(*value, Literal::Boolean(false))
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn parse_invalid_unknown_stage() {
        assert!(parse("foo bar").is_err());
    }

    #[test]
    fn parse_invalid_negative_limit() {
        assert!(parse("where lineNo > 0 | limit -5").is_err());
    }

    #[test]
    fn parse_empty_string_returns_error() {
        assert!(parse("").is_err());
    }

    #[test]
    fn parse_unterminated_string_errors() {
        assert!(parse("where raw.contains(\"oops").is_err());
    }

    #[test]
    fn parse_between_typed_range() {
        let p = parse_ok("where lineNo between 100 and 200");
        match &p.stages[0] {
            Stage::Where(Condition::Between { low, high, .. }) => {
                assert_eq!(*low, Literal::Integer(100));
                assert_eq!(*high, Literal::Integer(200));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn parse_between_rejects_null_bound() {
        assert!(parse("where lineNo between null and 10").is_err());
    }

    #[test]
    fn parse_like_pattern() {
        let p = parse_ok("where raw like \"ERR%\"");
        match &p.stages[0] {
            Stage::Where(Condition::StringCall {
                call: StringFn::Like(pat),
                ..
            }) => assert_eq!(pat, "ERR%"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn parse_like_requires_string_argument() {
        assert!(parse("where raw like 42").is_err());
    }

    // ── R-2: sort / export stages ───────────────────────────────────────

    #[test]
    fn parse_sort_stage_with_explicit_direction() {
        let p = parse_ok("where lineNo > 0 | sort lineNo desc");
        assert_eq!(
            p.stages[1],
            Stage::Sort {
                field: "lineNo".into(),
                direction: SortDirection::Desc,
            }
        );
    }

    #[test]
    fn parse_sort_stage_defaults_to_ascending() {
        let p = parse_ok("where lineNo > 0 | sort statusCode");
        assert_eq!(
            p.stages[1],
            Stage::Sort {
                field: "statusCode".into(),
                direction: SortDirection::Asc,
            }
        );
    }

    #[test]
    fn parse_export_stage() {
        let p = parse_ok("where lineNo > 0 | export \"out.csv\"");
        assert_eq!(
            p.stages[1],
            Stage::Export {
                path: "out.csv".into()
            }
        );
    }

    #[test]
    fn parse_export_requires_quoted_path() {
        assert!(parse("where lineNo > 0 | export out.csv").is_err());
        assert!(parse("where lineNo > 0 | export \"  \"").is_err());
    }

    // ── R-2: error positions ────────────────────────────────────────────

    fn syntax_position(src: &str) -> (usize, usize) {
        match parse(src).unwrap_err() {
            LogViewError::DslSyntax { line, column, .. } => (line, column),
            other => panic!("expected DslSyntax, got {other:?}"),
        }
    }

    #[test]
    fn syntax_errors_report_the_real_line_and_column() {
        // Every diagnostic used to say "line 1, column 1".
        assert_eq!(syntax_position("where lineNo > 0\n| bogus 3"), (2, 3));
        assert_eq!(syntax_position("where lineNo >"), (1, 15));
        assert_eq!(syntax_position("where lineNo > 0 | limit x"), (1, 26));
    }

    #[test]
    fn parse_logical_and_still_uses_double_amp_after_between_keyword_added() {
        // The new lowercase keyword `and` is consumed only by BETWEEN.
        // Logical AND (`&&`) must keep working unchanged.
        let p = parse_ok("where lineNo > 0 && raw.contains(\"x\")");
        assert!(matches!(p.stages[0], Stage::Where(Condition::And(_, _))));
    }
}
