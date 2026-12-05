//! # edicore-text — Document layer
//!
//! The lowest layer of the text editor rendering engine. Provides the Rope buffer, edit
//! operations, and Undo/Redo.
//!
//! Design principles (spec §1.3):
//! - P1. One-way dependencies: this crate does not depend on other edicore crates
//! - Positions are expressed only as logical positions (`LogicalLine` / `ByteOffset`) (spec §3.1)
//!
//! Strings under IME composition are never put into the Document (spec §4.4 / §8.2).
//! That is the caller's (Shell layer's) job; this crate receives only committed strings.

// Test code is outside the coding rules (the rules check requires this exact list).
#![cfg_attr(
    test,
    allow(
        clippy::too_many_lines,
        clippy::excessive_nesting,
        clippy::too_many_arguments,
        clippy::fn_params_excessive_bools,
        clippy::struct_excessive_bools,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::print_stdout,
        clippy::print_stderr
    )
)]

mod document;
mod line_break;
mod undo;

pub use document::{Document, LineEndingPolicy};
pub use line_break::{line_breaks, LineBreak, LineBreakIter};
pub use undo::UndoStack;

use std::ops::Range;

/// Logical line number (0-based). The only line representation in the Document layer (spec §3.1).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub struct LogicalLine(pub u32);

/// UTF-8 byte offset within a logical line (spec §3.1).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub struct ByteOffset(pub u32);

/// Logical position. The only position representation in the Document layer (spec §3.1).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct LogicalPos {
    pub line: LogicalLine,
    pub byte: ByteOffset,
}

/// Char index over the whole Rope. The input unit of `Document::edit`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub struct CharIndex(pub usize);

/// Edit result. The Layout layer uses it to re-lay out only the affected lines (spec §4.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditDelta {
    /// Range of logical lines that need re-layout (line numbers **after** the edit)
    pub dirty_lines: Range<LogicalLine>,
    /// Change in line count (negative for deletions)
    pub line_shift: i32,
    pub new_version: u64,
}

impl EditDelta {
    /// Merges two deltas into one (such as the result of applying an Undo group).
    #[must_use]
    pub fn merged(&self, other: &EditDelta) -> EditDelta {
        EditDelta {
            dirty_lines: LogicalLine(self.dirty_lines.start.0.min(other.dirty_lines.start.0))
                ..LogicalLine(self.dirty_lines.end.0.max(other.dirty_lines.end.0)),
            line_shift: self.line_shift + other.line_shift,
            new_version: self.new_version.max(other.new_version),
        }
    }
}
