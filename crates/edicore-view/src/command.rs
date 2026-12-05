//! Operations on the view (spec §12 M4/M5).
//!
//! Platform-specific input (`WM_KEYDOWN` / `WM_CHAR` / mouse) is translated into these
//! by the shell layer (edicore-win32). The View layer knows neither key codes nor
//! window messages.

use edicore_layout::LayoutPos;
use edicore_render::ClientPos;

/// Units of caret movement (spec §12 M4).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Motion {
    /// Previous / next grapheme cluster
    CharLeft,
    CharRight,
    /// Word boundary
    WordLeft,
    WordRight,
    /// Up / down by display row (a wrapped segment counts as one row)
    LineUp,
    LineDown,
    /// Start / end of the display row
    RowStart,
    RowEnd,
    /// Start of the logical line (toggles after-indent -> line start) / end
    LineStart,
    LineEnd,
    /// One screen's worth
    PageUp,
    PageDown,
    /// Start / end of the document
    DocStart,
    DocEnd,
}

/// Direction and unit of a deletion.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeleteUnit {
    /// Like Backspace (the preceding grapheme cluster)
    PrevChar,
    /// Like Delete (the following grapheme cluster)
    NextChar,
    PrevWord,
    NextWord,
    /// To the end of the line
    ToLineEnd,
    /// The whole line
    Line,
}

/// Operations on the view (spec §12 M4/M5).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ViewCommand {
    /// Insert committed text (from IME commit or `WM_CHAR`)
    InsertText(String),
    /// Insert a newline. The actual text inserted is decided by `LineEndingPolicy` (spec §4.3)
    InsertNewline,
    /// Insert a tab. With a selection spanning several lines, indents each of them instead
    InsertTab,
    /// With a selection spanning several lines, insert the text at the start of each of those
    /// lines; otherwise like `InsertText`. For typed indent characters such as a space
    Indent(String),
    /// Remove one leading character from each line the selection touches (or the caret's line)
    /// when it is one of these characters. One Undo step
    Unindent(String),
    /// Delete
    Delete(DeleteUnit),
    /// Move the caret. If `select` is true, keep the anchor and extend the selection
    Move {
        motion: Motion,
        select: bool,
    },
    /// Set the caret with the mouse
    ClickAt {
        at: ClientPos,
        select: bool,
    },
    /// Extend the selection by dragging
    DragTo {
        at: ClientPos,
    },
    /// Jump directly to a layout position (e.g. an Overview click)
    GoToLayoutPos {
        at: LayoutPos,
        select: bool,
    },
    /// Select all
    SelectAll,
    /// Select a word (double click)
    SelectWordAt {
        at: ClientPos,
    },
    /// Select a line (triple click)
    SelectLineAt {
        at: ClientPos,
    },
    Undo,
    Redo,
    Copy,
    Cut,
    Paste,
    /// Toggle insert / overwrite mode
    ToggleOverwrite,
    /// Relative scroll (positive = down). Does not move the caret
    ScrollLines(i32),
    /// Scroll so the caret is visible
    ScrollToCaret,
}

/// Result of applying a command (information the caller uses to decide redraw and scrolling).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[expect(clippy::struct_excessive_bools, reason = "legacy")]
pub struct CommandOutcome {
    /// The document changed
    pub edited: bool,
    /// The caret moved
    pub caret_moved: bool,
    /// The scroll position changed
    pub scrolled: bool,
    /// The selection changed
    pub selection_changed: bool,
}

impl CommandOutcome {
    #[must_use]
    pub fn merged(self, other: CommandOutcome) -> CommandOutcome {
        CommandOutcome {
            edited: self.edited || other.edited,
            caret_moved: self.caret_moved || other.caret_moved,
            scrolled: self.scrolled || other.scrolled,
            selection_changed: self.selection_changed || other.selection_changed,
        }
    }

    #[must_use]
    pub fn is_noop(self) -> bool {
        !self.edited && !self.caret_moved && !self.scrolled && !self.selection_changed
    }
}
