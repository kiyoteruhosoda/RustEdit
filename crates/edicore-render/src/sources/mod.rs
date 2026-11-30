//! Standard implementations of `DecorationSource` (spec §6.4).
//!
//! | Implementation | layer | Content |
//! |---|---|---|
//! | [`ActiveLineSource`] | 1 | Active-line background |
//! | [`DiffLineSource`] | 1 | Background of diff lines (unsaved / saved) |
//! | [`SelectionSource`] | 2 | Normal and rectangular selection |
//! | [`SearchHitSource`] | 2 | Search-hit background (visible range found by binary search) |
//! | [`HighlightMapSource`] | 3 | Syntax highlighting (`HighlightMap` to columns; spec §9.3) |
//! | [`ControlCharSource`] | 4 | Visualization of TAB / spaces / line breaks / EOF |
//! | [`ActiveLineUnderlineSource`] | 4 | Active-line underline |
//! | [`ColumnGuideSource`] | 4 | Column guide lines |
//! | [`ImeSource`] | 3/4/5 | Virtual overlay for the IME composition string |
//! | [`CaretSource`] | 5 | Carets (multiple supported) |
//!
//! All of them manage internal state with [`VersionedState`], separating updates from
//! the UI thread from `collect` by the renderer.

mod active_line;
mod caret;
mod column_guide;
mod control_char;
mod diff;
mod highlight;
mod ime;
mod search;
mod selection;

pub use active_line::{ActiveLineSource, ActiveLineUnderlineSource};
pub use caret::{Caret, CaretSource};
pub use column_guide::ColumnGuideSource;
pub use control_char::{ControlCharOptions, ControlCharSource, LineBreakInfo};
pub use diff::{DiffLine, DiffLineSource};
pub use highlight::{HighlightMap, HighlightMapSource};
pub use ime::{ImeClause, ImeComposition, ImeSource};
pub use search::{SearchHit, SearchHitSource};
pub use selection::{Selection, SelectionSource};

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// Monotonically increasing version for change detection.
#[derive(Default)]
pub(crate) struct Version(AtomicU64);

impl Version {
    pub(crate) fn bump(&self) {
        self.0.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn get(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
}

/// Versioned shared state (E-18).
///
/// Every `DecorationSource` implementation needs the same boilerplate: "hold the state
/// in a `Mutex` and advance an `AtomicU64` version only when it changes". Previously
/// each source wrote this itself, which easily led to differences such as forgetting
/// to call `version.bump()` or "bumping even though nothing changed".
///
/// If taking the lock fails (a poisoned `Mutex`), updates are discarded and reads
/// return the default. Drawing only needs to recover on the next frame; we do not panic.
pub(crate) struct VersionedState<T> {
    state: Mutex<T>,
    version: Version,
}

impl<T> VersionedState<T> {
    pub(crate) fn new(initial: T) -> VersionedState<T> {
        VersionedState {
            state: Mutex::new(initial),
            version: Version::default(),
        }
    }

    /// Replaces the state unconditionally and advances the version.
    pub(crate) fn set(&self, value: T) {
        if let Ok(mut s) = self.state.lock() {
            *s = value;
            self.version.bump();
        }
    }

    /// Replaces only if the content changes.
    pub(crate) fn set_if_changed(&self, value: T)
    where
        T: PartialEq,
    {
        if let Ok(mut s) = self.state.lock() {
            if *s != value {
                *s = value;
                self.version.bump();
            }
        }
    }

    /// Edits the state mutably. Advances the version only if `f` returns `true`.
    pub(crate) fn update(&self, f: impl FnOnce(&mut T) -> bool) {
        if let Ok(mut s) = self.state.lock() {
            if f(&mut s) {
                self.version.bump();
            }
        }
    }

    /// Reads the state and applies `f`. `None` if it cannot be locked.
    pub(crate) fn with<R>(&self, f: impl FnOnce(&T) -> R) -> Option<R> {
        self.state.lock().ok().map(|s| f(&s))
    }

    /// The current version.
    pub(crate) fn version(&self) -> u64 {
        self.version.get()
    }
}

impl<T: Clone> VersionedState<T> {
    /// A copy of the state. `None` if it cannot be locked.
    pub(crate) fn get(&self) -> Option<T> {
        self.with(Clone::clone)
    }
}

impl<T: Default> Default for VersionedState<T> {
    fn default() -> Self {
        VersionedState::new(T::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_if_changed_only_bumps_on_change() {
        let s = VersionedState::new(1u32);
        assert_eq!(s.version(), 0);
        s.set_if_changed(1);
        assert_eq!(s.version(), 0);
        s.set_if_changed(2);
        assert_eq!(s.version(), 1);
        assert_eq!(s.get(), Some(2));
    }

    #[test]
    fn update_controls_version_bump() {
        let s = VersionedState::new(vec![1u32]);
        s.update(|v| {
            v.push(2);
            true
        });
        assert_eq!(s.version(), 1);
        s.update(|_| false);
        assert_eq!(s.version(), 1);
        assert_eq!(s.with(Vec::len), Some(2));
    }
}
