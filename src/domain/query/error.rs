use std::fmt;

use crate::error::LogViewError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryUiErrorKind {
    Syntax,
    Evaluation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryUiError {
    pub kind: QueryUiErrorKind,
    pub message: String,
}

impl QueryUiError {
    pub fn syntax(message: impl Into<String>) -> Self {
        Self {
            kind: QueryUiErrorKind::Syntax,
            message: message.into(),
        }
    }

    pub fn evaluation(message: impl Into<String>) -> Self {
        Self {
            kind: QueryUiErrorKind::Evaluation,
            message: message.into(),
        }
    }
}

impl fmt::Display for QueryUiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl From<QueryUiError> for LogViewError {
    fn from(value: QueryUiError) -> Self {
        match value.kind {
            QueryUiErrorKind::Syntax => LogViewError::DslSyntax {
                message: value.message,
                line: 1,
                column: 1,
            },
            QueryUiErrorKind::Evaluation => LogViewError::Schema(value.message),
        }
    }
}
