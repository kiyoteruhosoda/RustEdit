//! IME composition state (spec §8.2 / §4.4 / E-4).
//!
//! # Invariant
//!
//! **The composition string never enters the `Document`.** Only on commit
//! (`WM_IME_ENDCOMPOSITION` or `GCS_RESULTSTR`) does it enter the text as a
//! `ViewCommand::InsertText`. This keeps half-converted fragments out of the Undo history,
//! and syntax analysis and search never see an uncommitted string.
//!
//! This module holds only a platform-independent **state machine**.
//! Receiving `WM_IME_*` and calling `ImmGetCompositionString` is
//! edicore-win32's job; it passes the results to [`ImeState::update`].

use edicore_layout::LogicalPos;
use edicore_render::sources::{ImeClause, ImeComposition};
use edicore_render::ImeClauseKind;

/// Composition content received from the IME (platform-independent representation).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct CompositionUpdate {
    /// Composition string
    pub text: String,
    /// Clause boundaries (byte ranges and kinds). If empty, the whole is treated as one clause
    pub clauses: Vec<ImeClause>,
    /// Caret position within the composition string (bytes)
    pub caret_byte: u32,
}

impl CompositionUpdate {
    /// A simple update consisting only of unconverted text.
    #[must_use]
    pub fn plain(text: impl Into<String>) -> CompositionUpdate {
        let text = text.into();
        let len = u32::try_from(text.len()).unwrap_or(0);
        CompositionUpdate {
            text,
            clauses: Vec::new(),
            caret_byte: len,
        }
    }

    /// The clause list, treating the whole as one clause when there are none.
    #[must_use]
    pub fn effective_clauses(&self) -> Vec<ImeClause> {
        if self.clauses.is_empty() {
            return vec![ImeClause {
                bytes: 0..u32::try_from(self.text.len()).unwrap_or(0),
                kind: ImeClauseKind::Input,
            }];
        }
        self.clauses.clone()
    }
}

/// Transition result of the IME state machine. The shell layer performs side effects per it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ImeTransition {
    /// Nothing happens
    None,
    /// Update the composition display (drawing only)
    Composing,
    /// The composition was committed. Insert this string into the text
    Commit(String),
    /// The composition was cancelled (just clear the display)
    Cancelled,
}

/// IME composition state (spec §8.2).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct ImeState {
    /// Composition start position (logical position in the committed text).
    /// `Some` only while composing
    origin: Option<LogicalPos>,
    current: Option<CompositionUpdate>,
    /// Whether the candidate window position should be updated (true only when the caret moves).
    ///
    /// Calling `ImmSetCandidateWindow` every time makes the candidate window flicker with some
    /// IMEs, so call it only when the caret actually moved (spec §8.2).
    candidate_window_dirty: bool,
}

impl ImeState {
    #[must_use]
    pub fn new() -> ImeState {
        ImeState::default()
    }

    /// Whether a composition is in progress.
    #[must_use]
    pub fn is_composing(&self) -> bool {
        self.current.is_some()
    }

    /// Composition start position.
    #[must_use]
    pub fn origin(&self) -> Option<LogicalPos> {
        self.origin
    }

    /// The current composition content.
    #[must_use]
    pub fn composition(&self) -> Option<&CompositionUpdate> {
        self.current.as_ref()
    }

    /// Equivalent of `WM_IME_STARTCOMPOSITION`. Fixes the composition start position.
    pub fn start(&mut self, origin: LogicalPos) -> ImeTransition {
        self.origin = Some(origin);
        self.current = Some(CompositionUpdate::default());
        self.candidate_window_dirty = true;
        ImeTransition::Composing
    }

    /// Equivalent of `WM_IME_COMPOSITION` (`GCS_COMPSTR`).
    pub fn update(&mut self, update: CompositionUpdate) -> ImeTransition {
        if self.origin.is_none() {
            // Safety net for IMEs that send COMPOSITION without START.
            // The caller cannot supply an origin, so do not start a composition.
            return ImeTransition::None;
        }
        let caret_changed = self
            .current
            .as_ref()
            .map_or(true, |c| c.caret_byte != update.caret_byte);
        if caret_changed {
            self.candidate_window_dirty = true;
        }
        self.current = Some(update);
        ImeTransition::Composing
    }

    /// Equivalent of `WM_IME_COMPOSITION` (`GCS_RESULTSTR`). Returns the committed string.
    pub fn commit(&mut self, text: String) -> ImeTransition {
        self.reset();
        if text.is_empty() {
            return ImeTransition::Cancelled;
        }
        ImeTransition::Commit(text)
    }

    /// Equivalent of `WM_IME_ENDCOMPOSITION`. Discards anything uncommitted.
    pub fn cancel(&mut self) -> ImeTransition {
        if self.current.is_none() && self.origin.is_none() {
            return ImeTransition::None;
        }
        self.reset();
        ImeTransition::Cancelled
    }

    fn reset(&mut self) {
        self.origin = None;
        self.current = None;
        self.candidate_window_dirty = false;
    }

    /// Takes whether the candidate window position should be updated (taking it clears it).
    pub fn take_candidate_window_dirty(&mut self) -> bool {
        std::mem::take(&mut self.candidate_window_dirty)
    }

    /// Notifies that the caret moved (so the candidate window follows).
    pub fn note_caret_moved(&mut self) {
        if self.is_composing() {
            self.candidate_window_dirty = true;
        }
    }

    /// Virtual overlay information for drawing (spec §8.2).
    ///
    /// The caller resolves and passes the layout position of `origin`.
    #[must_use]
    pub fn to_composition(&self, origin: edicore_layout::LayoutPos) -> Option<ImeComposition> {
        let current = self.current.as_ref()?;
        Some(ImeComposition {
            origin,
            text: current.text.clone(),
            clauses: current.clauses.clone(),
            caret_byte: current.caret_byte,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use edicore_text::{ByteOffset, LogicalLine};

    fn origin() -> LogicalPos {
        LogicalPos {
            line: LogicalLine(0),
            byte: ByteOffset(3),
        }
    }

    #[test]
    fn composition_never_reaches_the_document() {
        let mut ime = ImeState::new();
        assert_eq!(ime.start(origin()), ImeTransition::Composing);
        assert_eq!(
            ime.update(CompositionUpdate::plain("にほん")),
            ImeTransition::Composing
        );
        // While composing it never returns Commit = it never enters the text
        assert!(ime.is_composing());
        assert_eq!(ime.composition().map(|c| c.text.as_str()), Some("にほん"));

        assert_eq!(
            ime.commit("日本".to_owned()),
            ImeTransition::Commit("日本".to_owned())
        );
        assert!(!ime.is_composing());
        assert!(ime.origin().is_none());
    }

    #[test]
    fn cancel_discards_composition() {
        let mut ime = ImeState::new();
        ime.start(origin());
        ime.update(CompositionUpdate::plain("あ"));
        assert_eq!(ime.cancel(), ImeTransition::Cancelled);
        assert!(!ime.is_composing());
        // Cancelling twice is harmless
        assert_eq!(ime.cancel(), ImeTransition::None);
    }

    #[test]
    fn empty_commit_is_a_cancel() {
        let mut ime = ImeState::new();
        ime.start(origin());
        assert_eq!(ime.commit(String::new()), ImeTransition::Cancelled);
    }

    #[test]
    fn update_without_start_is_ignored() {
        let mut ime = ImeState::new();
        assert_eq!(
            ime.update(CompositionUpdate::plain("x")),
            ImeTransition::None
        );
        assert!(!ime.is_composing());
    }

    /// The candidate window is updated only when the caret moves (spec §8.2).
    #[test]
    fn candidate_window_updates_only_on_caret_move() {
        let mut ime = ImeState::new();
        ime.start(origin());
        assert!(ime.take_candidate_window_dirty());
        assert!(!ime.take_candidate_window_dirty(), "taking it clears it");

        // Not set by an update with the same caret position
        ime.update(CompositionUpdate {
            text: "あ".to_owned(),
            clauses: Vec::new(),
            caret_byte: 3,
        });
        assert!(
            ime.take_candidate_window_dirty(),
            "the first update counts as a change"
        );
        ime.update(CompositionUpdate {
            text: "あい".to_owned(),
            clauses: Vec::new(),
            caret_byte: 3,
        });
        assert!(!ime.take_candidate_window_dirty());

        // Set when the caret moves
        ime.update(CompositionUpdate {
            text: "あい".to_owned(),
            clauses: Vec::new(),
            caret_byte: 6,
        });
        assert!(ime.take_candidate_window_dirty());
    }

    #[test]
    fn empty_clauses_become_one_input_clause() {
        let u = CompositionUpdate::plain("abc");
        let clauses = u.effective_clauses();
        assert_eq!(clauses.len(), 1);
        assert_eq!(clauses[0].kind, ImeClauseKind::Input);
        assert_eq!(clauses[0].bytes, 0..3);
    }
}
