use time::OffsetDateTime;

use super::datetime_parser::format_rfc3339;

#[derive(Debug, Clone, PartialEq)]
pub enum TypedValue {
    String(String),
    Integer(i64),
    Decimal(f64),
    DateTime(OffsetDateTime),
    Boolean(bool),
    Null,
}

/// Lightweight discriminant of a `TypedValue` variant. Carries no payload —
/// safe to copy across layer boundaries when only the type is needed
/// (e.g. UI color mapping, schema diagnostics).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValueKind {
    String,
    Integer,
    Decimal,
    DateTime,
    Boolean,
    Null,
}

impl ValueKind {
    pub fn type_name(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Decimal => "decimal",
            Self::DateTime => "datetime",
            Self::Boolean => "boolean",
            Self::Null => "null",
        }
    }
}

/// A presentation-ready view of a `TypedValue`: rendered text together with
/// the value's `ValueKind`. UI layers consume `ValueCell` instead of
/// re-matching `TypedValue` variants, so per-variant formatting lives in one
/// place (the `ValueRenderer` strategies below).
#[derive(Debug, Clone)]
pub struct ValueCell {
    pub text: String,
    pub kind: ValueKind,
}

impl ValueCell {
    pub fn null() -> Self {
        Self {
            text: "null".to_string(),
            kind: ValueKind::Null,
        }
    }

    /// Convenience for legacy callers that consume `(text, type_name)` pairs.
    pub fn into_pair(self) -> (String, &'static str) {
        (self.text, self.kind.type_name())
    }
}

/// Strategy for converting one variant of `TypedValue` into a `ValueCell`.
/// One implementation per variant, dispatched via `TypedValue::renderer`.
trait ValueRenderer {
    fn render(&self) -> ValueCell;
}

struct StringRenderer<'a>(&'a str);
struct IntegerRenderer(i64);
struct DecimalRenderer(f64);
struct DateTimeRenderer<'a>(&'a OffsetDateTime);
struct BooleanRenderer(bool);
struct NullRenderer;

impl ValueRenderer for StringRenderer<'_> {
    fn render(&self) -> ValueCell {
        ValueCell {
            text: self.0.to_string(),
            kind: ValueKind::String,
        }
    }
}

impl ValueRenderer for IntegerRenderer {
    fn render(&self) -> ValueCell {
        ValueCell {
            text: self.0.to_string(),
            kind: ValueKind::Integer,
        }
    }
}

impl ValueRenderer for DecimalRenderer {
    fn render(&self) -> ValueCell {
        ValueCell {
            text: self.0.to_string(),
            kind: ValueKind::Decimal,
        }
    }
}

impl ValueRenderer for DateTimeRenderer<'_> {
    fn render(&self) -> ValueCell {
        ValueCell {
            text: format_rfc3339(self.0),
            kind: ValueKind::DateTime,
        }
    }
}

impl ValueRenderer for BooleanRenderer {
    fn render(&self) -> ValueCell {
        ValueCell {
            text: self.0.to_string(),
            kind: ValueKind::Boolean,
        }
    }
}

impl ValueRenderer for NullRenderer {
    fn render(&self) -> ValueCell {
        ValueCell::null()
    }
}

impl TypedValue {
    pub fn kind(&self) -> ValueKind {
        match self {
            Self::String(_) => ValueKind::String,
            Self::Integer(_) => ValueKind::Integer,
            Self::Decimal(_) => ValueKind::Decimal,
            Self::DateTime(_) => ValueKind::DateTime,
            Self::Boolean(_) => ValueKind::Boolean,
            Self::Null => ValueKind::Null,
        }
    }

    pub fn type_name(&self) -> &'static str {
        self.kind().type_name()
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// The single point that maps a variant to its renderer strategy. Every
    /// other display API delegates here, so adding a new variant means
    /// adding one renderer type + one match arm. Dispatch is monomorphized
    /// per arm (no `Box<dyn>`) so this stays cheap on the hot table / DSL
    /// rendering paths.
    pub fn to_cell(&self) -> ValueCell {
        match self {
            Self::String(s) => StringRenderer(s).render(),
            Self::Integer(n) => IntegerRenderer(*n).render(),
            Self::Decimal(d) => DecimalRenderer(*d).render(),
            Self::DateTime(dt) => DateTimeRenderer(dt).render(),
            Self::Boolean(b) => BooleanRenderer(*b).render(),
            Self::Null => NullRenderer.render(),
        }
    }

    pub fn to_display_cell(&self) -> (String, &'static str) {
        self.to_cell().into_pair()
    }

    pub fn as_text(&self) -> Option<String> {
        if self.is_null() {
            None
        } else {
            Some(self.to_cell().text)
        }
    }
}

impl std::fmt::Display for TypedValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_cell().text)
    }
}
