//! Caret and selection (spec §3.3 / §12 M4).

use edicore_layout::{Affinity, Column, LayoutSnapshot, LogicalPos};

/// A single caret.
///
/// The position is held as a **logical position**. Holding a layout position would make the
/// caret jump on every wrap-setting change or relayout (spec §3.1).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Caret {
    /// Caret position
    pub pos: LogicalPos,
    /// Selection anchor. `None` means no selection
    pub anchor: Option<LogicalPos>,
    /// Which side of a wrap boundary it belongs to (spec §3.3)
    pub affinity: Affinity,
    /// Column to keep across vertical moves (spec §3.3).
    ///
    /// So the caret can return to its original column after passing through short lines, it is
    /// not updated by vertical moves and is cleared by horizontal moves and edits.
    pub goal_col: Option<Column>,
}

impl Caret {
    #[must_use]
    pub fn at(pos: LogicalPos) -> Caret {
        Caret {
            pos,
            anchor: None,
            affinity: Affinity::Downstream,
            goal_col: None,
        }
    }

    /// The selection (normalized). `None` if there is no selection.
    #[must_use]
    pub fn selection(&self) -> Option<(LogicalPos, LogicalPos)> {
        let anchor = self.anchor?;
        if anchor == self.pos {
            return None;
        }
        Some(if pos_le(anchor, self.pos) {
            (anchor, self.pos)
        } else {
            (self.pos, anchor)
        })
    }

    #[must_use]
    pub fn has_selection(&self) -> bool {
        self.selection().is_some()
    }

    /// Clears the selection.
    pub fn clear_selection(&mut self) {
        self.anchor = None;
    }

    /// Starts a selection (places the anchor at the current position if there is none yet).
    pub fn begin_selection(&mut self) {
        if self.anchor.is_none() {
            self.anchor = Some(self.pos);
        }
    }

    /// The current layout position.
    #[must_use]
    pub fn layout_pos(&self, snap: &LayoutSnapshot) -> edicore_layout::LayoutPos {
        snap.to_layout_with_affinity(self.pos, self.affinity)
    }
}

/// Total order of logical positions (line -> byte).
#[must_use]
pub fn pos_le(a: LogicalPos, b: LogicalPos) -> bool {
    (a.line, a.byte) <= (b.line, b.byte)
}

/// Min / max of logical positions.
#[must_use]
pub fn pos_min_max(a: LogicalPos, b: LogicalPos) -> (LogicalPos, LogicalPos) {
    if pos_le(a, b) {
        (a, b)
    } else {
        (b, a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use edicore_text::{ByteOffset, LogicalLine};

    fn p(line: u32, byte: u32) -> LogicalPos {
        LogicalPos {
            line: LogicalLine(line),
            byte: ByteOffset(byte),
        }
    }

    #[test]
    fn selection_is_normalized() {
        let mut c = Caret::at(p(0, 5));
        assert!(!c.has_selection());
        c.anchor = Some(p(2, 1));
        assert_eq!(c.selection(), Some((p(0, 5), p(2, 1))));
        c.pos = p(3, 0);
        assert_eq!(c.selection(), Some((p(2, 1), p(3, 0))));
        // Same position as the anchor means no selection
        c.pos = p(2, 1);
        assert!(!c.has_selection());
    }

    #[test]
    fn begin_selection_is_idempotent() {
        let mut c = Caret::at(p(1, 0));
        c.begin_selection();
        c.pos = p(1, 4);
        c.begin_selection(); // the anchor does not move
        assert_eq!(c.anchor, Some(p(1, 0)));
        c.clear_selection();
        assert!(!c.has_selection());
    }
}
