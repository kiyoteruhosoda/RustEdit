//! Accessibility (spec §12 / E-13).
//!
//! This engine does not use the system caret (`CreateCaret`) and draws its own
//! (spec §8.5). The OS therefore has no way to know the caret position, and
//! screen readers **must be notified explicitly via UI Automation's `TextPattern`**.
//!
//! This module defines only the platform-independent "information needed for reading
//! aloud". Implementing `ITextProvider` / `ITextRangeProvider` and calling
//! `UiaRaiseAutomationEvent` is edicore-win32's job.

use edicore_layout::{LayoutSnapshot, LogicalPos};
use edicore_text::{ByteOffset, Document, LogicalLine};

/// Character offset within the whole document (the one-dimensional position
/// representation UI Automation's `TextPattern` requires).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash, Default)]
pub struct TextOffset(pub usize);

/// A text range to be read aloud.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TextRange {
    pub start: TextOffset,
    pub end: TextOffset,
    /// Text of the range (what the screen reader reads aloud)
    pub text: String,
}

/// Snapshot of the view state passed to the screen reader (E-13).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AccessibilityState {
    /// Caret position (character offset from the start of the document)
    pub caret: TextOffset,
    /// Logical line containing the caret (0-based)
    pub caret_line: LogicalLine,
    /// Column within the caret's logical line (0-based)
    pub caret_column: u32,
    /// Selection. `None` if there is no selection
    pub selection: Option<TextRange>,
    /// Total number of logical lines in the document
    pub line_count: u32,
    /// Total number of characters in the document
    pub char_count: usize,
    /// Text of the caret line (for line-by-line reading)
    pub caret_line_text: String,
}

/// Events to notify UI Automation of (E-13).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum AccessibilityEvent {
    /// The caret moved (`UIA_Text_TextSelectionChangedEventId`)
    CaretMoved,
    /// The selection changed (`UIA_Text_TextSelectionChangedEventId`)
    SelectionChanged,
    /// The document changed (`UIA_Text_TextChangedEventId`)
    TextChanged,
}

/// Where UI Automation notifications go (implemented by the shell layer).
pub trait AccessibilityNotifier {
    /// Called when the state changes. Implementations send the corresponding UIA event.
    fn notify(&mut self, event: AccessibilityEvent, state: &AccessibilityState);
}

/// An implementation that does not notify (for headless use and tests).
pub struct NoAccessibility;

impl AccessibilityNotifier for NoAccessibility {
    fn notify(&mut self, _event: AccessibilityEvent, _state: &AccessibilityState) {}
}

/// Logical position -> character offset within the whole document.
#[must_use]
pub fn to_text_offset(doc: &Document, pos: LogicalPos) -> TextOffset {
    let line_start = doc.line_to_char(pos.line).0;
    let line_text: String = doc.line(pos.line).into();
    let byte = (pos.byte.0 as usize).min(line_text.len());
    let byte = clamp_char_boundary(&line_text, byte);
    TextOffset(line_start + line_text[..byte].chars().count())
}

/// Character offset within the whole document -> logical position.
#[must_use]
pub fn from_text_offset(doc: &Document, offset: TextOffset) -> LogicalPos {
    let ch = offset.0.min(doc.len_chars());
    let line = doc.char_to_line(edicore_text::CharIndex(ch));
    let line_start = doc.line_to_char(line).0;
    let line_text: String = doc.line(line).into();
    let chars_in = ch.saturating_sub(line_start);
    let byte = line_text
        .char_indices()
        .nth(chars_in)
        .map_or(line_text.len(), |(b, _)| b);
    LogicalPos {
        line,
        byte: ByteOffset(u32::try_from(byte).unwrap_or(0)),
    }
}

/// Extracts the text of the given range (for reading aloud).
#[must_use]
pub fn text_of_range(doc: &Document, start: TextOffset, end: TextOffset) -> String {
    let a = start.0.min(doc.len_chars());
    let b = end.0.clamp(a, doc.len_chars());
    let full = doc.to_string();
    full.chars().skip(a).take(b - a).collect()
}

/// Builds a snapshot for reading aloud from the current view state.
#[must_use]
pub fn state_of(
    doc: &Document,
    snap: &LayoutSnapshot,
    caret: LogicalPos,
    selection: Option<(LogicalPos, LogicalPos)>,
) -> AccessibilityState {
    let caret_offset = to_text_offset(doc, caret);
    let selection = selection.map(|(a, b)| {
        let (start, end) = (to_text_offset(doc, a), to_text_offset(doc, b));
        TextRange {
            start,
            end,
            text: text_of_range(doc, start, end),
        }
    });
    AccessibilityState {
        caret: caret_offset,
        caret_line: caret.line,
        caret_column: snap.to_layout(caret).col.0,
        selection,
        line_count: doc.line_count(),
        char_count: doc.len_chars(),
        caret_line_text: doc.line(caret.line).into(),
    }
}

fn clamp_char_boundary(text: &str, mut byte: usize) -> usize {
    byte = byte.min(text.len());
    while byte > 0 && !text.is_char_boundary(byte) {
        byte -= 1;
    }
    byte
}

#[cfg(test)]
mod tests {
    use super::*;
    use edicore_layout::{FontMetrics, LayoutConfig, LayoutEngine};

    fn doc() -> Document {
        Document::from_text("hello\n日本語\nlast")
    }

    #[test]
    fn text_offset_roundtrips() {
        let doc = doc();
        for line in 0..doc.line_count() {
            let text: String = doc.line(LogicalLine(line)).into();
            for (b, _) in text.char_indices().chain([(text.len(), ' ')]) {
                let pos = LogicalPos {
                    line: LogicalLine(line),
                    byte: ByteOffset(u32::try_from(b).unwrap()),
                };
                let off = to_text_offset(&doc, pos);
                assert_eq!(from_text_offset(&doc, off), pos, "line {line} byte {b}");
            }
        }
    }

    #[test]
    fn selection_text_is_reported() {
        let doc = doc();
        let snap =
            LayoutEngine::new(LayoutConfig::default(), FontMetrics::headless()).rebuild_all(&doc);
        let start = LogicalPos {
            line: LogicalLine(0),
            byte: ByteOffset(1),
        };
        let end = LogicalPos {
            line: LogicalLine(1),
            byte: ByteOffset(3),
        };
        let state = state_of(&doc, &snap, end, Some((start, end)));
        let sel = state.selection.expect("selection");
        assert_eq!(sel.text, "ello\n日");
        assert_eq!(state.caret_line, LogicalLine(1));
        assert_eq!(state.caret_column, 2, "日 is 2 columns wide");
        assert_eq!(state.caret_line_text, "日本語");
        assert_eq!(state.line_count, 3);
    }

    #[test]
    fn caret_offset_matches_document_position() {
        let doc = doc();
        let snap =
            LayoutEngine::new(LayoutConfig::default(), FontMetrics::headless()).rebuild_all(&doc);
        let caret = LogicalPos {
            line: LogicalLine(2),
            byte: ByteOffset(2),
        };
        let state = state_of(&doc, &snap, caret, None);
        // "hello\n" (6) + "日本語\n" (4 chars) + "la" (2)
        assert_eq!(state.caret, TextOffset(6 + 4 + 2));
        assert!(state.selection.is_none());
    }
}
