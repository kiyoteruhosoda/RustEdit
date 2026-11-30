use super::ast::{Condition, FieldRef, SpecialField, Stage, StringFn};
use crate::types::MatchOptions;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacyFilterInput {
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
}

pub fn to_where_stage(filter: &LegacyFilterInput) -> Stage {
    Stage::Where(to_condition(filter))
}

pub fn to_condition(filter: &LegacyFilterInput) -> Condition {
    let field = FieldRef::Special(SpecialField::Raw);
    let (call, options) = match filter {
        LegacyFilterInput::Contains {
            pattern,
            case_sensitive,
            options,
        } => {
            let call = if options.whole_word {
                // Word boundaries have no literal spelling — express them
                // the way the compiled matcher does (R-8).
                StringFn::Regex(crate::domain::filter_pipeline::whole_word_literal_pattern(
                    pattern,
                    *case_sensitive,
                ))
            } else if *case_sensitive {
                StringFn::Contains(pattern.clone())
            } else {
                StringFn::Regex(
                    crate::domain::filter_pipeline::case_insensitive_literal_pattern(pattern),
                )
            };
            (call, *options)
        }
        LegacyFilterInput::Regex {
            pattern,
            case_sensitive,
            options,
        } => {
            let mut pattern = if options.whole_word {
                crate::domain::filter_pipeline::whole_word_regex_pattern(pattern)
            } else {
                pattern.clone()
            };
            if !*case_sensitive {
                pattern = format!("(?i){pattern}");
            }
            (StringFn::Regex(pattern), *options)
        }
    };
    let condition = Condition::StringCall { field, call };
    if options.invert {
        Condition::Not(Box::new(condition))
    } else {
        condition
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_inverted_filter_becomes_a_not_condition() {
        let cond = to_condition(&LegacyFilterInput::Contains {
            pattern: "noise".into(),
            case_sensitive: true,
            options: MatchOptions {
                whole_word: false,
                invert: true,
            },
        });
        assert!(matches!(cond, Condition::Not(_)));
    }

    #[test]
    fn a_whole_word_filter_becomes_a_bounded_regex() {
        let cond = to_condition(&LegacyFilterInput::Contains {
            pattern: "err".into(),
            case_sensitive: true,
            options: MatchOptions {
                whole_word: true,
                invert: false,
            },
        });
        match cond {
            Condition::StringCall {
                call: StringFn::Regex(p),
                ..
            } => assert_eq!(p, r"\berr\b"),
            other => panic!("expected a regex call, got {other:?}"),
        }
    }
}
