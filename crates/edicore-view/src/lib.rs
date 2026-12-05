//! # edicore-view — View layer
//!
//! Caret, editing, selection, clipboard and IME state (spec §12 M4/M5).
//!
//! This crate is the layer that makes a "minimal practical editor" work, and covers:
//!
//! - [`EditorView`]: bundles `Document` / `LayoutEngine` / `Viewport`, and
//!   takes [`ViewCommand`]s to edit, move, select and scroll
//! - [`Caret`]: a caret with affinity and a goal column (spec §3.3)
//! - [`Clipboard`][trait@Clipboard]: a platform-independent clipboard abstraction
//! - [`ImeState`]: a state machine that keeps the composition string out of `Document`
//!   (spec §8.2)
//! - [`accessibility`]: screen-reader information passed to UI Automation (E-13)
//!
//! Design principles:
//! - This crate does not know about the `windows` crate (spec §2.2). Key codes and
//!   window messages are translated into [`ViewCommand`] by edicore-win32
//! - The caret is held as a **logical position**. Holding a layout position would make it
//!   jump when the wrap setting changes (spec §3.1)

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

pub mod accessibility;
mod caret;
mod clipboard;
mod command;
mod ime;
mod view;
mod word;

pub use accessibility::{
    AccessibilityEvent, AccessibilityNotifier, AccessibilityState, NoAccessibility, TextOffset,
    TextRange,
};
pub use caret::{pos_le, pos_min_max, Caret};
pub use clipboard::{Clipboard, ClipboardError, MemoryClipboard, NoClipboard};
pub use command::{CommandOutcome, DeleteUnit, Motion, ViewCommand};
pub use ime::{CompositionUpdate, ImeState, ImeTransition};
pub use view::{EditorView, ViewError};
pub use word::{next_word_boundary, prev_word_boundary, word_range_at};

pub use edicore_layout::{
    Affinity, ByteOffset, Column, Document, FontMetrics, LayoutConfig, LayoutPos, LayoutRow,
    LayoutSnapshot, LogicalLine, LogicalPos, WrapMode,
};
pub use edicore_render::{ClientPos, Invalidation, InvalidationSet, Viewport};
