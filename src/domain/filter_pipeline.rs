use aho_corasick::AhoCorasick;

use crate::domain::query::{
    Stage,
    adapter::{LegacyFilterInput, to_where_stage},
};
use crate::error::LogViewError;
use crate::types::MatchOptions;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterStage {
    Contains {
        pattern: String,
        case_sensitive: bool,
        options: MatchOptions,
    },
    Regex {
        pattern: String,
        case_sensitive: bool,
        options: MatchOptions,
    },
    LineRange {
        start: u64,
        end: u64,
    },
    Dsl {
        pipeline: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedFilter {
    pub stage: FilterStage,
    pub label: String,
}

/// Regex source for a case-insensitive literal match. THE single home for
/// this construction — `SearchEngine`, `FilterStage` and the legacy query
/// adapter all call it, so a future change to the folding semantics cannot
/// leave the three matchers disagreeing (the C-1 fix had to be hand-applied
/// to two copies before this was shared).
pub fn case_insensitive_literal_pattern(pattern: &str) -> String {
    format!("(?i){}", regex::escape(pattern))
}

/// Regex source for a whole-word literal match (R-8). `\b` is the regex
/// crate's Unicode word boundary, so `err` no longer matches inside
/// `error` while `エラー` (no ASCII word chars around it) still matches.
pub fn whole_word_literal_pattern(pattern: &str, case_sensitive: bool) -> String {
    let flags = if case_sensitive { "" } else { "(?i)" };
    format!(r"{flags}\b{}\b", regex::escape(pattern))
}

/// Same, for a user-supplied regex: the pattern is wrapped rather than
/// escaped so `WARN|ERROR` keeps working.
pub fn whole_word_regex_pattern(pattern: &str) -> String {
    format!(r"\b(?:{pattern})\b")
}

/// A filter stage compiled ONCE for repeated per-line evaluation. The
/// `FilterStage` convenience methods rebuild the regex on every call, which
/// multiplied by line count during pipeline recompute and result-view
/// highlighting (S-5 / roadmap item 14). Callers that loop over lines must
/// compile first.
///
/// This is ALSO the search engine's compiled matcher — one type, one set of
/// case-folding rules, one span convention (byte offsets into the original
/// string), so the pipeline and the engine can never disagree again (the
/// C-1/C-2 class of bug had to be fixed in two matcher implementations).
pub enum CompiledFilter {
    /// Matches every line (empty Contains pattern).
    Always,
    /// Matches nothing (non-in-memory stage, or a pattern that failed to
    /// compile).
    Never,
    /// Case-sensitive literal (Aho-Corasick — the search engine's scan of
    /// every line in the file rides on this path).
    Literal { ac: AhoCorasick },
    /// Regex, or case-insensitive literal folded by the regex engine.
    Pattern { re: regex::Regex },
    /// `NOT <inner>` — selects the lines the inner matcher rejects (R-8).
    /// Highlighting is empty by construction: an excluded line has nothing
    /// to point at.
    Negated { inner: Box<CompiledFilter> },
}

impl CompiledFilter {
    /// Compile a literal (substring) pattern. Empty patterns match every
    /// line with no spans.
    pub fn literal(pattern: &str, case_sensitive: bool) -> Result<Self, LogViewError> {
        Self::literal_with(pattern, case_sensitive, MatchOptions::default())
    }

    /// [`literal`](Self::literal) with the R-8 match modifiers applied.
    pub fn literal_with(
        pattern: &str,
        case_sensitive: bool,
        options: MatchOptions,
    ) -> Result<Self, LogViewError> {
        if pattern.is_empty() {
            // "everything" inverted is "nothing" — an empty NOT filter must
            // not silently pass every line through.
            return Ok(if options.invert {
                Self::Never
            } else {
                Self::Always
            });
        }
        let base = if options.whole_word {
            Self::Pattern {
                re: regex::Regex::new(&whole_word_literal_pattern(pattern, case_sensitive))?,
            }
        } else if case_sensitive {
            let ac = AhoCorasick::builder()
                .build([pattern])
                .map_err(|e| LogViewError::Encoding(e.to_string()))?;
            Self::Literal { ac }
        } else {
            // Unicode-correct case folding (C-1): escape the literal and let
            // the regex engine fold — spans stay in original-string bytes
            // (C-2).
            Self::Pattern {
                re: regex::Regex::new(&case_insensitive_literal_pattern(pattern))?,
            }
        };
        Ok(base.negate_if(options.invert))
    }

    /// Compile a regex pattern.
    pub fn regex(pattern: &str, case_sensitive: bool) -> Result<Self, LogViewError> {
        Self::regex_with(pattern, case_sensitive, MatchOptions::default())
    }

    /// [`regex`](Self::regex) with the R-8 match modifiers applied.
    pub fn regex_with(
        pattern: &str,
        case_sensitive: bool,
        options: MatchOptions,
    ) -> Result<Self, LogViewError> {
        let source = if options.whole_word {
            whole_word_regex_pattern(pattern)
        } else {
            pattern.to_string()
        };
        let re = regex::RegexBuilder::new(&source)
            .case_insensitive(!case_sensitive)
            .build()?;
        Ok(Self::Pattern { re }.negate_if(options.invert))
    }

    fn negate_if(self, invert: bool) -> Self {
        if invert {
            Self::Negated {
                inner: Box::new(self),
            }
        } else {
            self
        }
    }

    pub fn matches(&self, line: &str) -> bool {
        match self {
            Self::Always => true,
            Self::Never => false,
            Self::Literal { ac } => ac.is_match(line),
            Self::Pattern { re } => re.is_match(line),
            Self::Negated { inner } => !inner.matches(line),
        }
    }

    /// Byte ranges of every match in `line` (original-string offsets).
    pub fn find_match_ranges(&self, line: &str) -> Vec<(usize, usize)> {
        match self {
            Self::Always | Self::Never | Self::Negated { .. } => Vec::new(),
            Self::Literal { ac } => ac.find_iter(line).map(|m| (m.start(), m.end())).collect(),
            Self::Pattern { re } => re.find_iter(line).map(|m| (m.start(), m.end())).collect(),
        }
    }
}

impl FilterStage {
    pub fn to_ast_stage(&self) -> Option<Stage> {
        match self {
            Self::Contains {
                pattern,
                case_sensitive,
                options,
            } => Some(to_where_stage(&LegacyFilterInput::Contains {
                pattern: pattern.clone(),
                case_sensitive: *case_sensitive,
                options: *options,
            })),
            Self::Regex {
                pattern,
                case_sensitive,
                options,
            } => Some(to_where_stage(&LegacyFilterInput::Regex {
                pattern: pattern.clone(),
                case_sensitive: *case_sensitive,
                options: *options,
            })),
            Self::LineRange { .. } | Self::Dsl { .. } => None,
        }
    }

    /// Compile this stage for repeated evaluation. Case-insensitive
    /// matching uses the regex engine so Unicode case folding is correct
    /// (C-1) and positions are original-string byte offsets (C-2).
    /// Un-compilable patterns become `Never` — the pipeline already
    /// validated them at entry, so an error here has no user to report to.
    pub fn compile(&self) -> CompiledFilter {
        match self {
            Self::Contains {
                pattern,
                case_sensitive,
                options,
            } => CompiledFilter::literal_with(pattern, *case_sensitive, *options)
                .unwrap_or(CompiledFilter::Never),
            Self::Regex {
                pattern,
                case_sensitive,
                options,
            } => CompiledFilter::regex_with(pattern, *case_sensitive, *options)
                .unwrap_or(CompiledFilter::Never),
            Self::LineRange { .. } | Self::Dsl { .. } => CompiledFilter::Never,
        }
    }

    /// One-shot convenience. Loops over many lines must `compile()` first
    /// (S-5) — this recompiles the pattern on every call.
    pub fn matches(&self, line: &str) -> bool {
        self.compile().matches(line)
    }

    pub fn supports_in_memory_match(&self) -> bool {
        matches!(self, Self::Contains { .. } | Self::Regex { .. })
    }

    /// One-shot convenience — see `matches` about loops.
    pub fn find_match_ranges(&self, line: &str) -> Vec<(usize, usize)> {
        self.compile().find_match_ranges(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contains(pattern: &str, case_sensitive: bool) -> FilterStage {
        FilterStage::Contains {
            pattern: pattern.to_string(),
            case_sensitive,
            options: MatchOptions::default(),
        }
    }

    fn contains_with(pattern: &str, options: MatchOptions) -> FilterStage {
        FilterStage::Contains {
            pattern: pattern.to_string(),
            case_sensitive: true,
            options,
        }
    }

    #[test]
    fn case_insensitive_contains_folds_non_ascii() {
        // ASCII-only folding (or a pre-lowercased needle) fails this (C-1).
        let stage = contains("ä", false);
        assert!(stage.matches("FÄHRE"));
        assert!(stage.matches("fähre"));
        assert!(!stage.matches("fabre"));
    }

    #[test]
    fn case_insensitive_ranges_are_original_string_offsets() {
        // "İstanbul ERROR": lowercasing "İ" (2 bytes) yields 3 bytes, so
        // offsets computed on the lowercased copy drift by one (C-2).
        let line = "İstanbul ERROR";
        let stage = contains("error", false);
        let ranges = stage.find_match_ranges(line);
        assert_eq!(ranges.len(), 1);
        let (s, e) = ranges[0];
        assert_eq!(&line[s..e], "ERROR");
    }

    // ── R-8: whole-word / exclude modifiers ─────────────────────────────

    #[test]
    fn whole_word_does_not_match_inside_a_longer_word() {
        let stage = contains_with(
            "err",
            MatchOptions {
                whole_word: true,
                invert: false,
            },
        );
        assert!(stage.matches("an err here"));
        assert!(stage.matches("(err)"));
        assert!(!stage.matches("an error here"));
    }

    #[test]
    fn whole_word_keeps_the_span_on_the_word_itself() {
        let stage = contains_with(
            "err",
            MatchOptions {
                whole_word: true,
                invert: false,
            },
        );
        let line = "error err error";
        let ranges = stage.find_match_ranges(line);
        assert_eq!(ranges.len(), 1);
        let (s, e) = ranges[0];
        assert_eq!(&line[s..e], "err");
    }

    #[test]
    fn invert_selects_the_lines_that_do_not_match() {
        let stage = contains_with(
            "heartbeat",
            MatchOptions {
                whole_word: false,
                invert: true,
            },
        );
        assert!(stage.matches("ERROR boom"));
        assert!(!stage.matches("heartbeat ok"));
        // An excluded line has nothing to highlight.
        assert!(stage.find_match_ranges("ERROR boom").is_empty());
    }

    #[test]
    fn an_empty_pattern_with_invert_matches_nothing() {
        // "not anything" is "nothing" — the empty-pattern shortcut must not
        // fall through to Always and pass the whole file.
        let stage = contains_with(
            "",
            MatchOptions {
                whole_word: false,
                invert: true,
            },
        );
        assert!(!stage.matches("any line at all"));
    }

    #[test]
    fn whole_word_regex_keeps_alternation_working() {
        let stage = FilterStage::Regex {
            pattern: "WARN|ERR".into(),
            case_sensitive: true,
            options: MatchOptions {
                whole_word: true,
                invert: false,
            },
        };
        assert!(stage.matches("a WARN here"));
        assert!(!stage.matches("a WARNING here"));
    }

    #[test]
    fn case_sensitive_contains_unchanged() {
        let stage = contains("ERROR", true);
        assert!(stage.matches("an ERROR here"));
        assert!(!stage.matches("an error here"));
        assert_eq!(
            stage.find_match_ranges("xx ERROR yy"),
            vec![(3usize, 8usize)]
        );
    }
}
