/// AST for the log-viewer DSL described in
/// `docs/ログビューア DSL 仕様書案.md`.
///
/// Pipeline form:
///
/// ```text
/// where <condition>
/// | context before <N> after <N>
/// | select <field>, <field>
/// | limit <N>
/// ```

#[derive(Debug, Clone, PartialEq)]
pub struct Pipeline {
    pub stages: Vec<Stage>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stage {
    Where(Condition),
    Context {
        before: u64,
        after: u64,
    },
    Select(Vec<String>),
    Limit(u64),
    /// `sort <field> [asc|desc]` — orders the emitted rows.
    Sort {
        field: String,
        direction: SortDirection,
    },
    /// `export "<path>"` — writes the emitted rows to a file. The format is
    /// derived from the extension (`.csv` / `.tsv` / `.jsonl`, else text).
    Export {
        path: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortDirection {
    #[default]
    Asc,
    Desc,
}

impl SortDirection {
    pub fn label(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Condition {
    And(Box<Condition>, Box<Condition>),
    Or(Box<Condition>, Box<Condition>),
    Not(Box<Condition>),
    Compare {
        field: FieldRef,
        op: CompOp,
        value: Literal,
    },
    /// `field BETWEEN low AND high` — typed range check, inclusive on
    /// both ends. Desugars to `field >= low && field <= high`, but kept
    /// as its own AST node so the evaluator can short-circuit and the
    /// parser can give better diagnostics.
    Between {
        field: FieldRef,
        low: Literal,
        high: Literal,
    },
    StringCall {
        field: FieldRef,
        call: StringFn,
    },
    NullCheck {
        field: FieldRef,
        is_null: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl CompOp {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Eq => "==",
            Self::Ne => "!=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum StringFn {
    Contains(String),
    StartsWith(String),
    EndsWith(String),
    Regex(String),
    /// SQL-style wildcard match: `%` matches any sequence, `_` matches
    /// a single character. Backslash escapes both metacharacters.
    Like(String),
    IsEmpty,
    IsNotEmpty,
    HasNonPrintable,
}

/// Field reference. `Special` are the always-available pseudo-fields from
/// section 7 of the spec; `Named` is anything else (resolved against the
/// active schema at execution time).
#[derive(Debug, Clone, PartialEq)]
pub enum FieldRef {
    Special(SpecialField),
    Named(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecialField {
    LineNo,
    Offset,
    Raw,
    /// UTF-8 byte length of `raw` — i.e. the line WITHOUT its terminator
    /// (N-21). `where byteLength == 5` matches a `hello` line regardless of
    /// LF / CRLF / missing final newline.
    ByteLength,
    /// On-disk byte length of the line INCLUDING its terminator, in the
    /// file's own encoding. The counterpart to `byteLength` for anyone who
    /// needs the physical extent of the record.
    RawByteLength,
    HasNonPrintable,
    NonPrintableCount,
    HasInvalidBytes,
}

impl SpecialField {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "lineNo" | "line_no" => Some(Self::LineNo),
            "offset" => Some(Self::Offset),
            "raw" => Some(Self::Raw),
            "byteLength" | "byte_length" => Some(Self::ByteLength),
            "rawByteLength" | "raw_byte_length" => Some(Self::RawByteLength),
            "hasNonPrintable" | "has_non_printable" => Some(Self::HasNonPrintable),
            "nonPrintableCount" | "non_printable_count" => Some(Self::NonPrintableCount),
            "hasInvalidBytes" | "has_invalid_bytes" => Some(Self::HasInvalidBytes),
            _ => None,
        }
    }

    pub fn canonical_name(self) -> &'static str {
        match self {
            Self::LineNo => "lineNo",
            Self::Offset => "offset",
            Self::Raw => "raw",
            Self::ByteLength => "byteLength",
            Self::RawByteLength => "rawByteLength",
            Self::HasNonPrintable => "hasNonPrintable",
            Self::NonPrintableCount => "nonPrintableCount",
            Self::HasInvalidBytes => "hasInvalidBytes",
        }
    }

    /// Every special field, in documentation order (completion / help UI).
    pub fn all() -> &'static [SpecialField] {
        &[
            Self::LineNo,
            Self::Offset,
            Self::Raw,
            Self::ByteLength,
            Self::RawByteLength,
            Self::HasNonPrintable,
            Self::NonPrintableCount,
            Self::HasInvalidBytes,
        ]
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    String(String),
    Integer(i64),
    Decimal(f64),
    Boolean(bool),
    Null,
}
