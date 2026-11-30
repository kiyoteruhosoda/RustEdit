use crate::{
    domain::schema::{FieldType, LogSchema},
    error::LogViewError,
    infra::encoding::{DecodeFailureState, decode_bytes},
    render::{byte_renderer::detect_non_printable_tokens, render_span::RenderConfig},
    types::{DecodeIndexBasis, DecoderPolicy, FileEncoding, LineRenderMetadata, TypedValue},
};

/// One field of a decoded row, retaining both the raw text (for display /
/// `raw`-based search) and the typed value (for `level == "ERROR"`-style
/// comparisons).
#[derive(Debug, Clone)]
pub struct DecodedField {
    pub name: String,
    pub raw_text: String,
    pub typed: TypedValue,
}

/// A row produced by a `RowDecoder`.
///
/// `raw_text` is the full decoded line (possibly with a trailing newline);
/// `fields` are the schema-aware projections, each carrying both raw text
/// and a typed representation.
#[derive(Debug, Clone)]
pub struct DecodedRow {
    pub raw_text: String,
    pub fields: Vec<DecodedField>,
    pub index_basis: DecodeIndexBasis,
    pub render_metadata: LineRenderMetadata,
}

impl DecodedRow {
    pub fn field(&self, name: &str) -> Option<&DecodedField> {
        self.fields.iter().find(|f| f.name == name)
    }
}

/// Polymorphic row decoder. Implementations decide:
///   1. how the raw bytes become text (encoding),
///   2. how the text is split into named fields (delimited / json / none),
///   3. how each field's text becomes a `TypedValue` (per-field FieldType).
///
/// The DSL engine treats every backend uniformly through this trait.
pub trait RowDecoder: Send + Sync {
    fn decode_row(&self, raw: &[u8]) -> Result<DecodedRow, LogViewError>;
    fn schema(&self) -> Option<&LogSchema>;
    fn policy(&self) -> DecoderPolicy;

    /// The named (non-special) fields this decoder can produce, when that
    /// set is knowable up front.
    ///
    /// `Some(names)` lets the planner reject typos in `select` and `where`
    /// (N-22). `None` means the field set is discovered per row — JSON Lines
    /// or delimited data without a schema — so a name can only be resolved
    /// at evaluation time and must not be rejected.
    fn known_field_names(&self) -> Option<Vec<String>> {
        self.schema()
            .map(|s| s.columns.iter().map(|c| c.name.clone()).collect())
    }
}

// ── Raw decoder (no schema) ──────────────────────────────────────────────────

pub struct RawDecoder {
    encoding: FileEncoding,
}

impl RawDecoder {
    pub fn new(encoding: FileEncoding) -> Self {
        Self { encoding }
    }
}

impl RowDecoder for RawDecoder {
    fn decode_row(&self, raw: &[u8]) -> Result<DecodedRow, LogViewError> {
        let decoded = decode_bytes(raw, self.encoding)?;
        let text = decoded.text;
        Ok(DecodedRow {
            raw_text: text.clone(),
            fields: vec![],
            index_basis: decoded.index_basis,
            render_metadata: LineRenderMetadata {
                has_invalid_bytes: decoded.failure_state
                    == DecodeFailureState::ReplacedInvalidSequence,
                non_printable_count: detect_non_printable_tokens(&text, &RenderConfig::default())
                    .len(),
            },
        })
    }

    fn schema(&self) -> Option<&LogSchema> {
        None
    }

    fn policy(&self) -> DecoderPolicy {
        DecoderPolicy::Raw
    }

    /// A raw line has no named fields — any `where level == ...` is a typo.
    fn known_field_names(&self) -> Option<Vec<String>> {
        Some(Vec::new())
    }
}

// ── Delimited decoder (CSV/TSV/etc) ──────────────────────────────────────────

pub struct DelimitedDecoder {
    encoding: FileEncoding,
    delimiter: char,
    schema: Option<LogSchema>,
}

impl DelimitedDecoder {
    pub fn new(encoding: FileEncoding, delimiter: char, schema: Option<LogSchema>) -> Self {
        Self {
            encoding,
            delimiter,
            schema,
        }
    }
}

impl RowDecoder for DelimitedDecoder {
    fn decode_row(&self, raw: &[u8]) -> Result<DecodedRow, LogViewError> {
        let decoded = decode_bytes(raw, self.encoding)?;
        let text = decoded.text;
        let body = text.trim_end_matches(['\n', '\r']);
        let parts: Vec<String> = split_delimited(body, self.delimiter);

        let fields = match &self.schema {
            Some(s) => s
                .columns
                .iter()
                .enumerate()
                .map(|(i, col)| {
                    let raw_text = parts.get(i).cloned().unwrap_or_default();
                    DecodedField {
                        typed: col.field_type.parse(&raw_text),
                        name: col.name.clone(),
                        raw_text,
                    }
                })
                .collect(),
            None => parts
                .iter()
                .enumerate()
                .map(|(i, p)| DecodedField {
                    name: format!("col{i}"),
                    typed: FieldType::String.parse(p),
                    raw_text: p.clone(),
                })
                .collect(),
        };

        Ok(DecodedRow {
            raw_text: text.clone(),
            fields,
            index_basis: decoded.index_basis,
            render_metadata: LineRenderMetadata {
                has_invalid_bytes: decoded.failure_state
                    == DecodeFailureState::ReplacedInvalidSequence,
                non_printable_count: detect_non_printable_tokens(&text, &RenderConfig::default())
                    .len(),
            },
        })
    }

    fn schema(&self) -> Option<&LogSchema> {
        self.schema.as_ref()
    }

    fn policy(&self) -> DecoderPolicy {
        DecoderPolicy::Delimited
    }

    /// Without a schema the columns are auto-named `col0..colN` from the
    /// widest row seen, so the set is not knowable before scanning.
    fn known_field_names(&self) -> Option<Vec<String>> {
        self.schema
            .as_ref()
            .map(|s| s.columns.iter().map(|c| c.name.clone()).collect())
    }
}

/// Split one delimited record into fields, honouring RFC 4180 quoting.
///
/// R-3: a plain `split(delimiter)` tore `"a,b",c` into three fields. The
/// `csv` crate was already a dependency but unused. Single-byte delimiters
/// go through it; a multi-byte (non-ASCII) delimiter is outside what the
/// crate accepts, so those fall back to the naive split — with no quoting
/// convention to respect, that is the correct reading anyway.
pub fn split_delimited(body: &str, delimiter: char) -> Vec<String> {
    let mut buf = [0u8; 4];
    let encoded = delimiter.encode_utf8(&mut buf);
    if encoded.len() != 1 {
        return body.split(delimiter).map(str::to_string).collect();
    }
    let mut rdr = csv::ReaderBuilder::new()
        .delimiter(encoded.as_bytes()[0])
        .has_headers(false)
        .flexible(true)
        // A record here is exactly one already-split line; embedded newlines
        // cannot occur, and disabling the terminator check keeps a stray
        // quote from swallowing the rest of the input.
        .from_reader(body.as_bytes());
    match rdr.records().next() {
        Some(Ok(rec)) => rec.iter().map(str::to_string).collect(),
        // Unbalanced quotes are DATA in a log file, not a fatal error:
        // fall back to the naive split so the line still renders.
        _ => body.split(delimiter).map(str::to_string).collect(),
    }
}

// ── JSON Lines decoder ───────────────────────────────────────────────────────

pub struct JsonlDecoder {
    encoding: FileEncoding,
    schema: Option<LogSchema>,
}

impl JsonlDecoder {
    pub fn new(encoding: FileEncoding, schema: Option<LogSchema>) -> Self {
        Self { encoding, schema }
    }
}

impl RowDecoder for JsonlDecoder {
    fn decode_row(&self, raw: &[u8]) -> Result<DecodedRow, LogViewError> {
        let decoded = decode_bytes(raw, self.encoding)?;
        let text = decoded.text;
        let trimmed = text.trim_end_matches(['\n', '\r']);
        // Malformed / empty lines are DATA, not a query-fatal error (N-5):
        // real JSONL logs routinely contain blank lines and stack traces.
        // Such a row keeps `raw` intact and yields Null for every schema
        // field, so `raw`-only queries still see the line and typed
        // conditions simply don't match it.
        let mut map = match serde_json::from_str::<serde_json::Value>(trimmed) {
            Ok(serde_json::Value::Object(m)) => m,
            Ok(_) | Err(_) => Default::default(),
        };

        let fields: Vec<DecodedField> = match &self.schema {
            Some(s) => s
                .columns
                .iter()
                .map(|col| {
                    let json_val = map.remove(&col.name).unwrap_or(serde_json::Value::Null);
                    let (raw_text, typed) = json_to_typed(&json_val, &col.field_type);
                    DecodedField {
                        name: col.name.clone(),
                        raw_text,
                        typed,
                    }
                })
                .collect(),
            None => map
                .into_iter()
                .map(|(k, v)| {
                    let (raw_text, typed) = json_to_typed_inferred(&v);
                    DecodedField {
                        name: k,
                        raw_text,
                        typed,
                    }
                })
                .collect(),
        };

        Ok(DecodedRow {
            raw_text: text.clone(),
            fields,
            index_basis: decoded.index_basis,
            render_metadata: LineRenderMetadata {
                has_invalid_bytes: decoded.failure_state
                    == DecodeFailureState::ReplacedInvalidSequence,
                non_printable_count: detect_non_printable_tokens(&text, &RenderConfig::default())
                    .len(),
            },
        })
    }

    fn schema(&self) -> Option<&LogSchema> {
        self.schema.as_ref()
    }

    fn policy(&self) -> DecoderPolicy {
        DecoderPolicy::JsonLines
    }

    /// Schema-less JSON Lines discovers its keys per row.
    fn known_field_names(&self) -> Option<Vec<String>> {
        self.schema
            .as_ref()
            .map(|s| s.columns.iter().map(|c| c.name.clone()).collect())
    }
}

/// Build a decoder appropriate for the given policy + optional schema.
pub fn build_decoder(
    policy: DecoderPolicy,
    schema: Option<&LogSchema>,
    encoding: FileEncoding,
) -> Box<dyn RowDecoder> {
    match policy {
        DecoderPolicy::Raw => Box::new(RawDecoder::new(encoding)),
        DecoderPolicy::Delimited => {
            let delimiter = schema.and_then(|s| s.delimiter).unwrap_or(',');
            Box::new(DelimitedDecoder::new(encoding, delimiter, schema.cloned()))
        }
        DecoderPolicy::JsonLines => Box::new(JsonlDecoder::new(encoding, schema.cloned())),
    }
}

// ── helpers ──────────────────────────────────────────────────────────────────

fn json_to_typed(v: &serde_json::Value, ty: &FieldType) -> (String, TypedValue) {
    let raw_text = json_value_to_text(v);
    let typed = match (v, ty) {
        (serde_json::Value::Null, _) => TypedValue::Null,
        (serde_json::Value::Bool(b), FieldType::Boolean) => TypedValue::Boolean(*b),
        (serde_json::Value::Number(n), FieldType::Integer) => n
            .as_i64()
            .map(TypedValue::Integer)
            .unwrap_or(TypedValue::Null),
        (serde_json::Value::Number(n), FieldType::Decimal) => n
            .as_f64()
            .map(TypedValue::Decimal)
            .unwrap_or(TypedValue::Null),
        _ => ty.parse(&raw_text),
    };
    (raw_text, typed)
}

fn json_to_typed_inferred(v: &serde_json::Value) -> (String, TypedValue) {
    let raw_text = json_value_to_text(v);
    let typed = match v {
        serde_json::Value::Null => TypedValue::Null,
        serde_json::Value::Bool(b) => TypedValue::Boolean(*b),
        serde_json::Value::Number(n) => n
            .as_i64()
            .map(TypedValue::Integer)
            .or_else(|| n.as_f64().map(TypedValue::Decimal))
            .unwrap_or(TypedValue::Null),
        serde_json::Value::String(s) => TypedValue::String(s.clone()),
        _ => TypedValue::String(raw_text.clone()),
    };
    (raw_text, typed)
}

fn json_value_to_text(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::Null => String::new(),
        serde_json::Value::Bool(b) => b.to_string(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::schema::SchemaField;
    use std::collections::BTreeMap;

    fn schema(columns: Vec<(&str, FieldType)>) -> LogSchema {
        LogSchema {
            name: "test".into(),
            format: "test".into(),
            encoding: None,
            delimiter: Some(','),
            columns: columns
                .into_iter()
                .map(|(n, t)| SchemaField {
                    name: n.into(),
                    field_type: t,
                })
                .collect(),
            metadata: BTreeMap::new(),
        }
    }

    #[test]
    fn raw_decoder_yields_no_fields() {
        let d = RawDecoder::new(FileEncoding::Utf8);
        let row = d.decode_row(b"hello\n").unwrap();
        assert!(row.fields.is_empty());
        assert!(row.raw_text.contains("hello"));
    }

    #[test]
    fn delimited_decoder_typed_fields() {
        let s = schema(vec![
            ("level", FieldType::String),
            ("statusCode", FieldType::Integer),
            ("ok", FieldType::Boolean),
        ]);
        let d = DelimitedDecoder::new(FileEncoding::Utf8, ',', Some(s));
        let row = d.decode_row(b"ERROR,500,true\n").unwrap();
        assert_eq!(
            row.field("level").unwrap().typed,
            TypedValue::String("ERROR".into())
        );
        assert_eq!(
            row.field("statusCode").unwrap().typed,
            TypedValue::Integer(500)
        );
        assert_eq!(row.field("ok").unwrap().typed, TypedValue::Boolean(true));
    }

    #[test]
    fn delimited_decoder_unparseable_becomes_null() {
        let s = schema(vec![("statusCode", FieldType::Integer)]);
        let d = DelimitedDecoder::new(FileEncoding::Utf8, ',', Some(s));
        let row = d.decode_row(b"abc\n").unwrap();
        assert_eq!(row.field("statusCode").unwrap().typed, TypedValue::Null);
    }

    // ── R-3: CSV quoting ────────────────────────────────────────────────

    #[test]
    fn quoted_field_containing_the_delimiter_stays_one_column() {
        let d = DelimitedDecoder::new(FileEncoding::Utf8, ',', None);
        let row = d.decode_row(b"\"a,b\",c\n").unwrap();
        let values: Vec<&str> = row.fields.iter().map(|f| f.raw_text.as_str()).collect();
        assert_eq!(values, vec!["a,b", "c"]);
    }

    #[test]
    fn doubled_quotes_inside_a_quoted_field_are_unescaped() {
        let d = DelimitedDecoder::new(FileEncoding::Utf8, ',', None);
        let row = d.decode_row(b"\"say \"\"hi\"\"\",tail\n").unwrap();
        let values: Vec<&str> = row.fields.iter().map(|f| f.raw_text.as_str()).collect();
        assert_eq!(values, vec!["say \"hi\"", "tail"]);
    }

    #[test]
    fn quoting_applies_to_schema_bound_columns_too() {
        let s = schema(vec![
            ("message", FieldType::String),
            ("statusCode", FieldType::Integer),
        ]);
        let d = DelimitedDecoder::new(FileEncoding::Utf8, ',', Some(s));
        let row = d.decode_row(b"\"boom, badly\",500\n").unwrap();
        assert_eq!(
            row.field("message").unwrap().typed,
            TypedValue::String("boom, badly".into())
        );
        assert_eq!(
            row.field("statusCode").unwrap().typed,
            TypedValue::Integer(500)
        );
    }

    #[test]
    fn unbalanced_quotes_fall_back_to_a_plain_split() {
        // A stray quote is data in a log, not a reason to lose the line.
        let d = DelimitedDecoder::new(FileEncoding::Utf8, ',', None);
        let row = d.decode_row(b"a\"b,c\n").unwrap();
        assert_eq!(row.fields.len(), 2);
    }

    #[test]
    fn tsv_delimiter_still_splits() {
        let d = DelimitedDecoder::new(FileEncoding::Utf8, '\t', None);
        let row = d.decode_row(b"a\tb\tc\n").unwrap();
        assert_eq!(row.fields.len(), 3);
    }

    #[test]
    fn multibyte_delimiter_uses_the_plain_split_path() {
        let d = DelimitedDecoder::new(FileEncoding::Utf8, '　', None);
        let row = d.decode_row("a　b　c\n".as_bytes()).unwrap();
        assert_eq!(row.fields.len(), 3);
    }

    #[test]
    fn jsonl_decoder_with_schema() {
        let s = schema(vec![
            ("level", FieldType::String),
            ("statusCode", FieldType::Integer),
        ]);
        let d = JsonlDecoder::new(FileEncoding::Utf8, Some(s));
        let row = d
            .decode_row(b"{\"level\":\"WARN\",\"statusCode\":404}\n")
            .unwrap();
        assert_eq!(
            row.field("level").unwrap().typed,
            TypedValue::String("WARN".into())
        );
        assert_eq!(
            row.field("statusCode").unwrap().typed,
            TypedValue::Integer(404)
        );
    }

    #[test]
    fn jsonl_malformed_line_yields_null_fields_not_error() {
        // N-5 regression: one bad line (blank line, stack trace, truncated
        // write) aborted the entire DSL query with "JSON Lines parse error".
        let s = schema(vec![("level", FieldType::String)]);
        let d = JsonlDecoder::new(FileEncoding::Utf8, Some(s));

        for raw in [&b"\n"[..], b"not json at all\n", b"{\"level\":\n"] {
            let row = d.decode_row(raw).expect("malformed line must decode");
            assert_eq!(row.field("level").unwrap().typed, TypedValue::Null);
        }
        // raw text is preserved for `raw`-based queries.
        let row = d.decode_row(b"not json at all\n").unwrap();
        assert!(row.raw_text.contains("not json at all"));
    }

    #[test]
    fn jsonl_decoder_without_schema_infers_type() {
        let d = JsonlDecoder::new(FileEncoding::Utf8, None);
        let row = d
            .decode_row(b"{\"x\":1,\"y\":2.5,\"z\":\"hi\",\"b\":true}\n")
            .unwrap();
        assert_eq!(row.field("x").unwrap().typed, TypedValue::Integer(1));
        assert_eq!(row.field("y").unwrap().typed, TypedValue::Decimal(2.5));
        assert_eq!(
            row.field("z").unwrap().typed,
            TypedValue::String("hi".into())
        );
        assert_eq!(row.field("b").unwrap().typed, TypedValue::Boolean(true));
    }
}
