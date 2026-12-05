//! Diagnostics, the debug log and the messages background workers send.

use super::*;

#[derive(Clone, Debug, Default)]
pub struct HiddenByteDiagnostics {
    pub line_no: Option<u64>,
    pub config_signature: u64,
    pub hidden_count: usize,
}

// ── Debug log ─────────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub enum LogLevel {
    Info,
    #[allow(dead_code)]
    Debug,
    #[allow(dead_code)]
    Warn,
    Error,
}

impl std::fmt::Display for LogLevel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Info => write!(f, "INFO"),
            Self::Debug => write!(f, "DEBUG"),
            Self::Warn => write!(f, "WARN"),
            Self::Error => write!(f, "ERROR"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct DebugEntry {
    pub level: LogLevel,
    pub message: String,
    #[allow(dead_code)]
    pub timestamp: std::time::Instant,
}

pub struct DebugLog {
    entries: VecDeque<DebugEntry>,
    capacity: usize,
}

impl DebugLog {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    pub fn push(&mut self, level: LogLevel, message: impl Into<String>) {
        if self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(DebugEntry {
            level,
            message: message.into(),
            timestamp: std::time::Instant::now(),
        });
    }

    pub fn info(&mut self, msg: impl Into<String>) {
        self.push(LogLevel::Info, msg);
    }
    #[allow(dead_code)]
    pub fn debug(&mut self, msg: impl Into<String>) {
        self.push(LogLevel::Debug, msg);
    }
    #[allow(dead_code)]
    pub fn warn(&mut self, msg: impl Into<String>) {
        self.push(LogLevel::Warn, msg);
    }
    pub fn error(&mut self, msg: impl Into<String>) {
        self.push(LogLevel::Error, msg);
    }

    pub fn entries(&self) -> &VecDeque<DebugEntry> {
        &self.entries
    }
}

// ── Background task messages ──────────────────────────────────────────────────

pub enum IndexMsg {
    Progress { bytes: u64, total: u64 },
    Done(Box<LogFile>),
    Error(String),
}

pub enum SearchMsg {
    Match(SearchMatch),
    Done {
        scanned: u64,
        cancelled: bool,
        truncated: bool,
    },
    Error(String),
}

/// Outcome of a background reload / tail scan (R-1).
pub enum ReloadMsg {
    Progress {
        bytes: u64,
        total: u64,
    },
    /// Full rebuild finished — replace the whole index.
    Rebuilt(Box<rust_log_view::types::LineIndex>),
    /// Append-only growth — splice the scanned tail on.
    Tail(Box<rust_log_view::infra::index_builder::IndexTail>),
    Error(String),
}

pub enum QueryMsg {
    Row(QueryRow),
    Audit(DslExecutionAuditLog),
    Done {
        scanned: u64,
        cancelled: bool,
        view_model: ResultViewModel,
    },
    Error(String),
}
