//! Conditions of a `where` stage: compiled once (regexes pre-built), then evaluated per row.

use super::*;

// ── Compiled condition (regexes pre-built) ───────────────────────────────────

/// The right-hand side of a comparison, after compilation.
///
/// N-25: a datetime literal without an offset is NOT an instant yet. It is
/// resolved against the offset of the value it is compared with, so
/// `between "2026-04-01" and "2026-04-02"` means midnight-to-midnight IN THE
/// LOG'S timezone rather than in UTC.
#[derive(Debug, Clone)]
pub(super) enum Operand {
    Value(QueryValue),
    LocalDateTime(PrimitiveDateTime),
}

impl Operand {
    /// The value to compare against `lhs`.
    pub(super) fn resolve_against(&self, lhs: &QueryValue) -> QueryValue {
        match self {
            Self::Value(v) => v.clone(),
            Self::LocalDateTime(naive) => {
                let offset = offset_of(lhs).unwrap_or_else(utc);
                DateTimeLiteral::Local(*naive)
                    .resolve(offset)
                    .map(QueryValue::DateTime)
                    .unwrap_or(QueryValue::Null)
            }
        }
    }
}

pub(super) enum CompiledCondition {
    And(Box<CompiledCondition>, Box<CompiledCondition>),
    Or(Box<CompiledCondition>, Box<CompiledCondition>),
    Not(Box<CompiledCondition>),
    Compare {
        field: FieldRef,
        op: CompOp,
        value: Operand,
    },
    Contains {
        field: FieldRef,
        needle: String,
    },
    StartsWith {
        field: FieldRef,
        prefix: String,
    },
    EndsWith {
        field: FieldRef,
        suffix: String,
    },
    Regex {
        field: FieldRef,
        re: Regex,
    },
    StringEmpty {
        field: FieldRef,
        negated: bool,
    },
    HasNonPrintable {
        field: FieldRef,
    },
    /// Pre-compiled `LIKE` pattern. The regex is anchored and already
    /// has SQL `%`/`_` semantics applied; nothing else to do at eval time.
    Like {
        field: FieldRef,
        re: Regex,
    },
    Between {
        field: FieldRef,
        low: Operand,
        high: Operand,
    },
    NullCheck {
        field: FieldRef,
        is_null: bool,
    },
}

pub(super) fn compile_condition(
    cond: &Condition,
    schema: Option<&LogSchema>,
) -> Result<CompiledCondition, LogViewError> {
    Ok(match cond {
        Condition::And(l, r) => CompiledCondition::And(
            Box::new(compile_condition(l, schema)?),
            Box::new(compile_condition(r, schema)?),
        ),
        Condition::Or(l, r) => CompiledCondition::Or(
            Box::new(compile_condition(l, schema)?),
            Box::new(compile_condition(r, schema)?),
        ),
        Condition::Not(c) => CompiledCondition::Not(Box::new(compile_condition(c, schema)?)),
        Condition::Compare { field, op, value } => {
            let typed = lift_literal(value, field, schema)?;
            CompiledCondition::Compare {
                field: field.clone(),
                op: *op,
                value: typed,
            }
        }
        Condition::StringCall { field, call } => match call {
            StringFn::Contains(s) => CompiledCondition::Contains {
                field: field.clone(),
                needle: s.clone(),
            },
            StringFn::StartsWith(s) => CompiledCondition::StartsWith {
                field: field.clone(),
                prefix: s.clone(),
            },
            StringFn::EndsWith(s) => CompiledCondition::EndsWith {
                field: field.clone(),
                suffix: s.clone(),
            },
            StringFn::Regex(s) => CompiledCondition::Regex {
                field: field.clone(),
                re: Regex::new(s)?,
            },
            StringFn::Like(p) => CompiledCondition::Like {
                field: field.clone(),
                re: Regex::new(&like_to_regex(p))?,
            },
            StringFn::IsEmpty => CompiledCondition::StringEmpty {
                field: field.clone(),
                negated: false,
            },
            StringFn::IsNotEmpty => CompiledCondition::StringEmpty {
                field: field.clone(),
                negated: true,
            },
            StringFn::HasNonPrintable => CompiledCondition::HasNonPrintable {
                field: field.clone(),
            },
        },
        Condition::Between { field, low, high } => CompiledCondition::Between {
            field: field.clone(),
            low: lift_literal(low, field, schema)?,
            high: lift_literal(high, field, schema)?,
        },
        Condition::NullCheck { field, is_null } => CompiledCondition::NullCheck {
            field: field.clone(),
            is_null: *is_null,
        },
    })
}

/// Mirror of `domain::query::evaluator::like_to_regex` — kept here so
/// the compile pass doesn't reach across the layer boundary.
pub(super) fn like_to_regex(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 4);
    out.push('^');
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(next @ ('%' | '_' | '\\')) => {
                    if matches!(next, '\\') {
                        out.push_str(r"\\");
                    } else {
                        out.push(next);
                    }
                }
                Some(other) => {
                    out.push_str(&regex::escape("\\"));
                    out.push_str(&regex::escape(&other.to_string()));
                }
                None => out.push_str(&regex::escape("\\")),
            },
            '%' => out.push_str(".*"),
            '_' => out.push('.'),
            other => out.push_str(&regex::escape(&other.to_string())),
        }
    }
    out.push('$');
    out
}

/// Coerce a literal into the type expected by the field, where known.
///
/// A datetime literal keeps its "did it carry an offset?" distinction
/// (N-25) instead of being pinned to UTC here.
pub(super) fn lift_literal(
    lit: &Literal,
    field: &FieldRef,
    schema: Option<&LogSchema>,
) -> Result<Operand, LogViewError> {
    let target_type = field_type_of(field, schema);
    let coerced = match (lit, target_type) {
        (Literal::String(s), Some(FieldType::DateTime)) => {
            return Ok(match parse_datetime_literal(s) {
                Some(DateTimeLiteral::Fixed(dt)) => Operand::Value(QueryValue::DateTime(dt)),
                Some(DateTimeLiteral::Local(naive)) => Operand::LocalDateTime(naive),
                // Not a datetime at all — `null`, per the type rules, so the
                // comparison simply never matches.
                None => Operand::Value(QueryValue::Null),
            });
        }
        (Literal::String(s), Some(FieldType::Integer)) => FieldType::Integer.parse(s),
        (Literal::String(s), Some(FieldType::Decimal)) => FieldType::Decimal.parse(s),
        (Literal::String(s), Some(FieldType::Boolean)) => FieldType::Boolean.parse(s),
        (Literal::String(s), _) => QueryValue::String(s.clone()),
        (Literal::Integer(n), _) => QueryValue::Integer(*n),
        (Literal::Decimal(d), _) => QueryValue::Decimal(*d),
        (Literal::Boolean(b), _) => QueryValue::Boolean(*b),
        (Literal::Null, _) => QueryValue::Null,
    };
    Ok(Operand::Value(coerced))
}

pub(super) fn field_type_of(field: &FieldRef, schema: Option<&LogSchema>) -> Option<FieldType> {
    match field {
        FieldRef::Special(SpecialField::LineNo)
        | FieldRef::Special(SpecialField::Offset)
        | FieldRef::Special(SpecialField::ByteLength)
        | FieldRef::Special(SpecialField::RawByteLength)
        | FieldRef::Special(SpecialField::NonPrintableCount) => Some(FieldType::Integer),
        FieldRef::Special(SpecialField::Raw) => Some(FieldType::String),
        FieldRef::Special(SpecialField::HasNonPrintable)
        | FieldRef::Special(SpecialField::HasInvalidBytes) => Some(FieldType::Boolean),
        FieldRef::Named(name) => schema
            .and_then(|s| s.field(name))
            .map(|f| f.field_type.clone()),
    }
}

// ── Evaluation ───────────────────────────────────────────────────────────────

pub(super) fn eval_condition(
    cond: &CompiledCondition,
    entry: &LineEntry,
    row: &DecodedRow,
) -> bool {
    match cond {
        CompiledCondition::And(l, r) => {
            eval_condition(l, entry, row) && eval_condition(r, entry, row)
        }
        CompiledCondition::Or(l, r) => {
            eval_condition(l, entry, row) || eval_condition(r, entry, row)
        }
        CompiledCondition::Not(c) => !eval_condition(c, entry, row),
        CompiledCondition::Compare { field, op, value } => {
            let lhs = resolve_value(field, entry, row);
            let rhs = value.resolve_against(&lhs);
            compare_typed(&lhs, *op, &rhs)
        }
        CompiledCondition::Contains { field, needle } => string_view(field, entry, row)
            .map(|s| s.contains(needle.as_str()))
            .unwrap_or(false),
        CompiledCondition::StartsWith { field, prefix } => string_view(field, entry, row)
            .map(|s| s.starts_with(prefix.as_str()))
            .unwrap_or(false),
        CompiledCondition::EndsWith { field, suffix } => string_view(field, entry, row)
            .map(|s| s.ends_with(suffix.as_str()))
            .unwrap_or(false),
        CompiledCondition::Regex { field, re } => string_view(field, entry, row)
            .map(|s| re.is_match(&s))
            .unwrap_or(false),
        CompiledCondition::StringEmpty { field, negated } => {
            let empty = string_view(field, entry, row)
                .map(|s| s.is_empty())
                .unwrap_or(true);
            if *negated { !empty } else { empty }
        }
        CompiledCondition::HasNonPrintable { field } => string_view(field, entry, row)
            .map(|s| has_non_printable(&s))
            .unwrap_or(false),
        CompiledCondition::Like { field, re } => string_view(field, entry, row)
            .map(|s| re.is_match(&s))
            .unwrap_or(false),
        CompiledCondition::Between { field, low, high } => {
            let lhs = resolve_value(field, entry, row);
            if lhs.is_null() {
                return false;
            }
            let (low, high) = (low.resolve_against(&lhs), high.resolve_against(&lhs));
            compare_typed(&lhs, CompOp::Ge, &low) && compare_typed(&lhs, CompOp::Le, &high)
        }
        CompiledCondition::NullCheck { field, is_null } => {
            let lhs = resolve_value(field, entry, row);
            if *is_null {
                lhs.is_null()
            } else {
                !lhs.is_null()
            }
        }
    }
}

pub(super) fn has_non_printable(text: &str) -> bool {
    text.contains("\\x00")
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

pub(super) fn resolve_value(field: &FieldRef, entry: &LineEntry, row: &DecodedRow) -> QueryValue {
    match field {
        FieldRef::Special(s) => special_value(*s, entry, row),
        FieldRef::Named(name) => row
            .field(name)
            .map(|f| f.typed.clone())
            .unwrap_or(QueryValue::Null),
    }
}

pub(super) fn string_view(field: &FieldRef, entry: &LineEntry, row: &DecodedRow) -> Option<String> {
    match field {
        FieldRef::Special(SpecialField::Raw) => Some(strip_newline(row.raw_text.clone())),
        _ => resolve_value(field, entry, row).as_text(),
    }
}

pub(super) fn compare_typed(lhs: &QueryValue, op: CompOp, rhs: &QueryValue) -> bool {
    use std::cmp::Ordering;
    let ord: Option<Ordering> = match (lhs, rhs) {
        (QueryValue::Null, _) | (_, QueryValue::Null) => None,
        (QueryValue::Integer(a), QueryValue::Integer(b)) => Some(a.cmp(b)),
        (QueryValue::Decimal(a), QueryValue::Decimal(b)) => a.partial_cmp(b),
        (QueryValue::Integer(a), QueryValue::Decimal(b)) => (*a as f64).partial_cmp(b),
        (QueryValue::Decimal(a), QueryValue::Integer(b)) => a.partial_cmp(&(*b as f64)),
        (QueryValue::String(a), QueryValue::String(b)) => Some(a.cmp(b)),
        (QueryValue::DateTime(a), QueryValue::DateTime(b)) => Some(a.cmp(b)),
        (QueryValue::Boolean(a), QueryValue::Boolean(b)) => Some(a.cmp(b)),
        _ => None,
    };
    match (op, ord) {
        (CompOp::Eq, Some(Ordering::Equal)) => true,
        // `!=` must be the exact negation of `==`: incomparable operands
        // (type mismatch, Null involved) are "not equal", so Ne is true
        // even when no ordering exists.
        (CompOp::Ne, o) => o != Some(Ordering::Equal),
        (CompOp::Lt, Some(Ordering::Less)) => true,
        (CompOp::Le, Some(o)) => o != Ordering::Greater,
        (CompOp::Gt, Some(Ordering::Greater)) => true,
        (CompOp::Ge, Some(o)) => o != Ordering::Less,
        _ => false,
    }
}
