use thiserror::Error;

#[derive(Debug, Error)]
pub enum LogViewError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Encoding error: {0}")]
    Encoding(String),

    #[error("Invalid UTF-16 sequence")]
    InvalidUtf16,

    #[error("Regex error: {0}")]
    Regex(#[from] regex::Error),

    #[error("Cache error: {0}")]
    Cache(#[from] rusqlite::Error),

    #[error("Search was cancelled")]
    SearchCancelled,

    #[error("Invalid line range: start={start} end={end}")]
    InvalidLineRange { start: u64, end: u64 },

    #[error("Schema error: {0}")]
    Schema(String),

    #[error("DSL syntax error at line {line}, column {column}: {message}")]
    DslSyntax {
        message: String,
        line: usize,
        column: usize,
    },
}
