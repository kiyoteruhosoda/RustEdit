//! Undo/Redo stack (spec §4.4).
//!
//! A classic stack holding the inverse of edits. Consecutive input is grouped, with 500ms or
//! non-character input as the boundary. Strings under IME composition never enter the
//! Document (spec §8.2), so fragments from mid-composition never get mixed into the history.

/// Record of one edit. The inverse is applied by swapping `removed` and `inserted`.
#[derive(Clone, Debug)]
pub(crate) struct EditRecord {
    /// Edit start position (char index over the whole Rope)
    pub char_start: usize,
    /// Text removed by this edit
    pub removed: String,
    /// Text inserted by this edit
    pub inserted: String,
}

impl EditRecord {
    /// Whether the edit counts as "character input". Only insertions without deletion and
    /// without line breaks.
    fn is_char_input(&self) -> bool {
        self.removed.is_empty()
            && !self.inserted.is_empty()
            && !self.inserted.contains(['\n', '\r'])
    }
}

/// Threshold for grouping boundaries (spec §4.4).
const GROUP_INTERVAL_MS: u64 = 500;

/// Undo/Redo stack.
#[derive(Default)]
pub struct UndoStack {
    undo: Vec<Vec<EditRecord>>,
    redo: Vec<Vec<EditRecord>>,
    /// Identifier of each group (same order as `undo` / `redo`). It takes a new value each time
    /// a group's content changes, so if "the identifier at the top of Undo" is the same, the
    /// document content is the same too. Used to compare with the saved state (modified mark).
    undo_ids: Vec<u64>,
    redo_ids: Vec<u64>,
    /// Identifier of the group being taken out (held only between pop and push)
    in_flight_id: u64,
    next_id: u64,
    last_edit_ms: Option<u64>,
    last_was_char_input: bool,
}

impl UndoStack {
    #[must_use]
    pub fn new() -> UndoStack {
        UndoStack::default()
    }

    /// Records an edit. The Redo history is discarded as soon as a new edit comes in.
    pub(crate) fn push(&mut self, record: EditRecord, timestamp_ms: u64) {
        self.redo.clear();
        self.redo_ids.clear();

        let within_interval = self
            .last_edit_ms
            .is_some_and(|last| timestamp_ms.saturating_sub(last) <= GROUP_INTERVAL_MS);
        let is_char = record.is_char_input();
        let continue_group =
            within_interval && is_char && self.last_was_char_input && !self.undo.is_empty();

        let id = self.fresh_id();
        if continue_group {
            if let Some(group) = self.undo.last_mut() {
                group.push(record);
            }
            if let Some(last) = self.undo_ids.last_mut() {
                *last = id;
            }
        } else {
            self.undo.push(vec![record]);
            self.undo_ids.push(id);
        }
        self.last_edit_ms = Some(timestamp_ms);
        self.last_was_char_input = is_char;
    }

    /// Takes out the group to undo.
    ///
    /// The caller is responsible for returning it with [`UndoStack::push_redo`] after applying it
    /// in reverse.
    /// Taking out and returning are separate because `clone()`ing the edit records to push
    /// them onto the Redo side would need extra peak memory for one copy of the deleted text
    /// in a large replacement (E-20).
    pub(crate) fn pop_undo(&mut self) -> Option<Vec<EditRecord>> {
        let group = self.undo.pop()?;
        self.in_flight_id = self.undo_ids.pop().unwrap_or(0);
        // Prevent appending after the group is finalized
        self.last_edit_ms = None;
        self.last_was_char_input = false;
        Some(group)
    }

    /// Returns a group that has been applied in reverse to the Redo side.
    pub(crate) fn push_redo(&mut self, group: Vec<EditRecord>) {
        self.redo.push(group);
        self.redo_ids.push(self.in_flight_id);
    }

    /// Takes out the group to redo.
    ///
    /// The caller returns it with [`UndoStack::push_undo_group`] after reapplying it.
    pub(crate) fn pop_redo(&mut self) -> Option<Vec<EditRecord>> {
        let group = self.redo.pop()?;
        self.in_flight_id = self.redo_ids.pop().unwrap_or(0);
        self.last_edit_ms = None;
        self.last_was_char_input = false;
        Some(group)
    }

    /// Returns a reapplied group to the Undo side.
    pub(crate) fn push_undo_group(&mut self, group: Vec<EditRecord>) {
        self.undo.push(group);
        self.undo_ids.push(self.in_flight_id);
    }

    fn fresh_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Identifier of the current content. 0 if nothing has been edited.
    #[must_use]
    pub fn state_id(&self) -> u64 {
        self.undo_ids.last().copied().unwrap_or(0)
    }

    /// Makes the next input a new group. If characters typed right after saving were merged
    /// into the group from before the save, Undo could no longer return exactly to the saved state.
    pub fn break_group(&mut self) {
        self.last_edit_ms = None;
        self.last_was_char_input = false;
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
}
