//! UI workspace controller.
//!
//! Owns workspace-level UI state (active tab, view mode, jump history,
//! navigation cursor) and the interpretation of [`Action`] requests.
//!
//! The contract from `UI → Application` is:
//!
//! ```text
//! UI event → AppState::dispatch(Action) → WorkspaceController::apply
//!                                       ├─ mutates WorkspaceState / OpenFile.ui
//!                                       └─ may emit application::CommandBus calls
//! ```
//!
//! `app.rs` is the wiring layer — it forwards UI events into `dispatch` and
//! does not branch on `Action` itself.
//!
//! ViewMode ↔ ActiveView conversions live here so that the rest of the code
//! talks in terms of `ActiveView` (per-file UI projection) while the
//! controller is the only place that bridges them.
use crate::app::{ActiveView, AppState, HiddenByteNavigationPort, OpenFile};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ViewMode {
    Log,
    Search,
    Table,
}

impl From<ActiveView> for ViewMode {
    fn from(value: ActiveView) -> Self {
        match value {
            ActiveView::LogView => Self::Log,
            ActiveView::SearchResults => Self::Search,
            ActiveView::Table => Self::Table,
        }
    }
}

impl From<ViewMode> for ActiveView {
    fn from(value: ViewMode) -> Self {
        match value {
            ViewMode::Log => ActiveView::LogView,
            ViewMode::Search => ActiveView::SearchResults,
            ViewMode::Table => ActiveView::Table,
        }
    }
}

/// Workspace-level tab tracking.
///
/// Filter mode (Contains / Regex / DSL / …) is owned by the search panel
/// because that's the single thing that mutates and reads it. Keeping
/// it out of `TabState` honours Single Responsibility — the workspace
/// controller cares about which tab is active, not how that tab's panel
/// is currently configured.
#[derive(Clone, Copy, Debug, Default)]
pub struct TabState {
    pub active_tab: Option<usize>,
}

#[derive(Clone, Copy, Debug)]
pub struct WorkspaceState {
    pub tabs: TabState,
    pub view_mode: ViewMode,
}

impl Default for WorkspaceState {
    fn default() -> Self {
        Self {
            tabs: TabState::default(),
            view_mode: ViewMode::Log,
        }
    }
}

/// All UI-originating intents that mutate workspace / per-tab UI state.
///
/// New variants must extend this enum; the controller's `match` is
/// exhaustive so a missing branch becomes a compile error rather than a
/// silent no-op.
#[derive(Clone, Copy, Debug)]
pub enum Action {
    CreateTab {
        index: usize,
    },
    SwitchTab {
        index: usize,
    },
    SwitchViewMode {
        mode: ViewMode,
    },
    FindNext,
    FindPrev,
    JumpToLine {
        line_no: u64,
    },
    /// Jump the active tab's cursor to the next line that contains
    /// non-printable / invalid bytes. Used by the "find next hidden
    /// bytes" command (F8) to navigate binary regions in textual logs.
    JumpToNextHiddenByteLine,
    NavigateBack,
    NavigateForward,
    /// Close the currently active tab. No-op if no tab is open.
    CloseActiveTab,
    /// Cycle to the next / previous tab in `open_files`. Wraps around.
    NextTab,
    PrevTab,
    /// Cancel any running search / DSL on the active tab.
    CancelRunning,
    /// Mark / unmark a line in the active tab (R-8). `None` targets the
    /// currently selected line.
    ToggleBookmark {
        line_no: Option<u64>,
    },
    /// Jump to the next / previous bookmark, wrapping at the ends.
    NextBookmark,
    PrevBookmark,
    /// Drop every bookmark in the active tab.
    ClearBookmarks,
}

#[derive(Clone, Debug, Default)]
pub struct NavigationState {
    pub matches: Vec<u64>,
    pub cursor: Option<usize>,
    pub history: JumpHistory,
}

#[derive(Clone, Debug, Default)]
pub struct JumpHistory {
    entries: Vec<u64>,
    cursor: Option<usize>,
}

impl NavigationState {
    pub fn current_match_line(&self) -> Option<u64> {
        self.cursor.and_then(|i| self.matches.get(i).copied())
    }

    fn select_match_index(&mut self, index: usize) -> Option<u64> {
        let line_no = *self.matches.get(index)?;
        self.cursor = Some(index);
        Some(line_no)
    }

    fn next_match_index(&self) -> Option<usize> {
        let len = self.matches.len();
        if len == 0 {
            return None;
        }
        Some(self.cursor.map(|i| (i + 1) % len).unwrap_or(0))
    }

    fn prev_match_index(&self) -> Option<usize> {
        let len = self.matches.len();
        if len == 0 {
            return None;
        }
        Some(
            self.cursor
                .map(|i| if i == 0 { len - 1 } else { i - 1 })
                .unwrap_or(len - 1),
        )
    }

    pub(crate) fn push_history(&mut self, line_no: u64) {
        self.history.push(line_no);
    }

    fn back(&mut self) -> Option<u64> {
        self.history.back()
    }

    fn forward(&mut self) -> Option<u64> {
        self.history.forward()
    }

    pub(crate) fn sync_cursor_to_line(&mut self, line_no: u64) {
        self.cursor = self.matches.iter().position(|&ln| ln == line_no);
    }
}

impl JumpHistory {
    fn push(&mut self, line_no: u64) {
        if let Some(cursor) = self.cursor
            && cursor + 1 < self.entries.len()
        {
            self.entries.truncate(cursor + 1);
        }
        if self.entries.last().copied() == Some(line_no) {
            self.cursor = self.entries.len().checked_sub(1);
            return;
        }
        self.entries.push(line_no);
        self.cursor = self.entries.len().checked_sub(1);
    }

    fn back(&mut self) -> Option<u64> {
        let cursor = self.cursor?;
        if cursor == 0 {
            return None;
        }
        let next = cursor - 1;
        self.cursor = Some(next);
        self.entries.get(next).copied()
    }

    fn forward(&mut self) -> Option<u64> {
        let cursor = self.cursor?;
        let next = cursor + 1;
        if next >= self.entries.len() {
            return None;
        }
        self.cursor = Some(next);
        self.entries.get(next).copied()
    }
}

/// Stateless dispatcher that interprets [`Action`]s against [`AppState`].
///
/// This object is intentionally a unit struct — all controller state lives
/// inside `AppState::workspace` and the per-tab `OpenFile` records. Keeping
/// the controller stateless lets `AppState` remain the single source of
/// truth, while still concentrating the interpretation logic in one place.
pub struct WorkspaceController;

impl WorkspaceController {
    #[expect(clippy::too_many_lines, reason = "legacy")]
    pub fn apply(state: &mut AppState, action: Action) {
        match action {
            Action::CreateTab { index } | Action::SwitchTab { index } => {
                state.active_file = Some(index);
                state.workspace.tabs.active_tab = Some(index);
                if let Some(file) = state.open_files.get(index) {
                    state.workspace.view_mode = file.ui.view.into();
                }
            }
            Action::SwitchViewMode { mode } => {
                state.workspace.view_mode = mode;
                if let Some(file) = state.active_mut() {
                    file.ui.show_in(mode.into());
                }
            }
            Action::FindNext => {
                if let Some(file) = state.active_mut()
                    && let Some(next_idx) = file.navigation.next_match_index()
                {
                    Self::focus_match_index(file, next_idx);
                    state.workspace.view_mode = ViewMode::Log;
                }
            }
            Action::FindPrev => {
                if let Some(file) = state.active_mut()
                    && let Some(prev_idx) = file.navigation.prev_match_index()
                {
                    Self::focus_match_index(file, prev_idx);
                    state.workspace.view_mode = ViewMode::Log;
                }
            }
            Action::JumpToLine { line_no } => state.request_jump_to_line(line_no),
            Action::NavigateBack => {
                if let Some(file) = state.active_mut()
                    && let Some(line_no) = file.navigation.back()
                {
                    Self::focus_history_line(file, line_no);
                    state.workspace.view_mode = ViewMode::Log;
                }
            }
            Action::NavigateForward => {
                if let Some(file) = state.active_mut()
                    && let Some(line_no) = file.navigation.forward()
                {
                    Self::focus_history_line(file, line_no);
                    state.workspace.view_mode = ViewMode::Log;
                }
            }
            Action::JumpToNextHiddenByteLine => {
                let target = state
                    .active()
                    .and_then(|f| f.next_hidden_byte_line(f.ui.selected_line));
                if let Some(line_no) = target {
                    state.request_jump_to_line(line_no);
                }
            }
            Action::CloseActiveTab => {
                if let Some(idx) = state.active_file {
                    state.close_file(idx);
                }
            }
            Action::NextTab => {
                let len = state.open_files.len();
                if len > 0 {
                    let next = state.active_file.map(|i| (i + 1) % len).unwrap_or(0);
                    Self::apply(state, Action::SwitchTab { index: next });
                }
            }
            Action::PrevTab => {
                let len = state.open_files.len();
                if len > 0 {
                    let prev = state
                        .active_file
                        .map(|i| if i == 0 { len - 1 } else { i - 1 })
                        .unwrap_or(0);
                    Self::apply(state, Action::SwitchTab { index: prev });
                }
            }
            Action::CancelRunning => {
                if let Some(file) = state.active() {
                    file.cancel_search();
                    file.cancel_query();
                }
            }
            Action::ToggleBookmark { line_no } => {
                let Some(file) = state.active_mut() else {
                    return;
                };
                let Some(target) = line_no.or(file.ui.selected_line) else {
                    state.notify_info("Bookmark: select a line first");
                    return;
                };
                let added = file.toggle_bookmark(target);
                let total = file.bookmarks.len();
                if added {
                    state.notify_info(format!("Bookmarked line {target} ({total} total)"));
                } else {
                    state.notify_info(format!("Bookmark removed at line {target} ({total} left)"));
                }
            }
            Action::NextBookmark | Action::PrevBookmark => {
                let target = state.active().and_then(|f| {
                    let from = f.ui.selected_line;
                    match action {
                        Action::NextBookmark => f.next_bookmark(from),
                        _ => f.prev_bookmark(from),
                    }
                });
                match target {
                    Some(line_no) => {
                        state.request_jump_to_line(line_no);
                        state.workspace.view_mode = ViewMode::Log;
                    }
                    None => state.notify_info("No bookmarks in this tab"),
                }
            }
            Action::ClearBookmarks => {
                if let Some(file) = state.active_mut() {
                    file.bookmarks.clear();
                }
                state.notify_info("Bookmarks cleared");
            }
        }
    }

    /// Move focus to a match position: select+scroll+switch to LogView, push
    /// the jump history, and sync the navigation cursor for that line.
    fn focus_match_index(file: &mut OpenFile, index: usize) -> Option<u64> {
        let line_no = file.navigation.select_match_index(index)?;
        file.navigation.push_history(line_no);
        file.navigation.sync_cursor_to_line(line_no);
        file.ui.focus_line(line_no, ActiveView::LogView);
        Some(line_no)
    }

    /// Re-focus a line replayed from jump history (back/forward) without
    /// pushing a new history entry.
    fn focus_history_line(file: &mut OpenFile, line_no: u64) {
        file.navigation.sync_cursor_to_line(line_no);
        file.ui.focus_line(line_no, ActiveView::LogView);
    }
}
