//! Clipboard abstraction (spec §12 M4).
//!
//! This crate does not know about Win32 (spec §2.2), so the actual
//! `OpenClipboard` / `SetClipboardData` are implemented by edicore-win32.

use std::fmt;

/// A clipboard operation failure.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ClipboardError {
    /// Cannot be acquired, e.g. because another process has it open
    Unavailable,
    /// Contains only non-text content
    NotText,
    /// Platform API failure (details in the message)
    Platform(String),
}

impl fmt::Display for ClipboardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClipboardError::Unavailable => f.write_str("クリップボードを開けません"),
            ClipboardError::NotText => f.write_str("クリップボードにテキストがありません"),
            ClipboardError::Platform(msg) => write!(f, "クリップボード操作に失敗しました: {msg}"),
        }
    }
}

impl std::error::Error for ClipboardError {}

/// Clipboard (spec §12 M4).
pub trait Clipboard {
    /// Gets the text. May return `Ok("")` even when empty.
    fn get_text(&mut self) -> Result<String, ClipboardError>;
    /// Sets the text.
    fn set_text(&mut self, text: &str) -> Result<(), ClipboardError>;
}

/// An in-process-only clipboard (for tests and headless use).
#[derive(Default)]
pub struct MemoryClipboard {
    text: String,
}

impl MemoryClipboard {
    #[must_use]
    pub fn new() -> MemoryClipboard {
        MemoryClipboard::default()
    }

    #[must_use]
    pub fn contents(&self) -> &str {
        &self.text
    }
}

impl Clipboard for MemoryClipboard {
    fn get_text(&mut self) -> Result<String, ClipboardError> {
        Ok(self.text.clone())
    }

    fn set_text(&mut self, text: &str) -> Result<(), ClipboardError> {
        self.text.clear();
        self.text.push_str(text);
        Ok(())
    }
}

/// An environment without a clipboard (always fails).
pub struct NoClipboard;

impl Clipboard for NoClipboard {
    fn get_text(&mut self) -> Result<String, ClipboardError> {
        Err(ClipboardError::Unavailable)
    }

    fn set_text(&mut self, _text: &str) -> Result<(), ClipboardError> {
        Err(ClipboardError::Unavailable)
    }
}
