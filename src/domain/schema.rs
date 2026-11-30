use std::collections::BTreeMap;
use std::path::Path;

use crate::error::LogViewError;
use crate::{domain::query::datetime_parser::parse_datetime_relaxed, types::TypedValue};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FieldType {
    String,
    Integer,
    Decimal,
    DateTime,
    Boolean,
}

impl FieldType {
    pub fn label(&self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Integer => "integer",
            Self::Decimal => "decimal",
            Self::DateTime => "datetime",
            Self::Boolean => "boolean",
        }
    }

    /// Polymorphic text → typed parser used by every decoder backend.
    ///
    /// Empty strings become `Null`. Strings that don't satisfy the declared
    /// type (e.g. `"abc"` for `Integer`) also become `Null` rather than
    /// failing — typed conditions on a null field always evaluate to false,
    /// per the spec.
    pub fn parse(&self, raw: &str) -> TypedValue {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return TypedValue::Null;
        }
        match self {
            Self::String => TypedValue::String(raw.to_string()),
            Self::Integer => trimmed
                .parse::<i64>()
                .map(TypedValue::Integer)
                .unwrap_or(TypedValue::Null),
            Self::Decimal => trimmed
                .parse::<f64>()
                .map(TypedValue::Decimal)
                .unwrap_or(TypedValue::Null),
            Self::Boolean => match trimmed.to_ascii_lowercase().as_str() {
                "true" | "1" | "yes" | "y" => TypedValue::Boolean(true),
                "false" | "0" | "no" | "n" => TypedValue::Boolean(false),
                _ => TypedValue::Null,
            },
            Self::DateTime => parse_datetime_relaxed(trimmed)
                .map(TypedValue::DateTime)
                .unwrap_or(TypedValue::Null),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SchemaField {
    pub name: String,
    pub field_type: FieldType,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LogSchema {
    pub name: String,
    pub format: String,
    pub encoding: Option<String>,
    pub delimiter: Option<char>,
    pub columns: Vec<SchemaField>,
    pub metadata: BTreeMap<String, String>,
}

impl LogSchema {
    pub fn validate(&self) -> Result<(), LogViewError> {
        if self.name.trim().is_empty() {
            return Err(LogViewError::Schema("schema name is empty".into()));
        }
        if self.columns.is_empty() {
            return Err(LogViewError::Schema("schema columns are empty".into()));
        }
        Ok(())
    }

    pub fn field(&self, name: &str) -> Option<&SchemaField> {
        self.columns.iter().find(|f| f.name == name)
    }
}

pub trait SchemaRepository: Send + Sync {
    fn save_for_file(&self, file_path: &Path, schema: &LogSchema) -> Result<(), LogViewError>;
    fn load_for_file(&self, file_path: &Path) -> Result<Option<LogSchema>, LogViewError>;
    fn delete_for_file(&self, file_path: &Path) -> Result<(), LogViewError>;
}
