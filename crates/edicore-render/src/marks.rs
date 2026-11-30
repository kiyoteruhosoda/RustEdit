//! Mark model for the Gutter / Overview (spec §6.1 / §9.2 / E-9 / E-10).
//!
//! These are the contents of the Gutter and Overview areas rather than decorations of
//! the body text, so they are passed as frame parameters rather than as a
//! `DecorationSource`. Here too the renderer does not interpret meaning; it only draws
//! the shape that corresponds to each kind (P4).

use edicore_layout::{LayoutRow, LogicalLine};

/// Change state of a line (spec §9.2 / E-10).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum ChangeKind {
    /// Unsaved change (orange)
    Unsaved,
    /// Saved change (green)
    Saved,
}

/// State of a fold toggle (E-10).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum FoldState {
    /// Foldable (currently expanded)
    Expanded,
    /// Folded
    Collapsed,
}

/// A mark drawn in the Gutter (E-10). Tied to a logical line.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct GutterMark {
    pub change: Option<ChangeKind>,
    pub bookmark: bool,
    pub fold: Option<FoldState>,
}

impl GutterMark {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.change.is_none() && !self.bookmark && self.fold.is_none()
    }
}

/// Index from logical line → Gutter mark (E-10).
///
/// Holds a sequence sorted by ascending logical line number; at draw time it uses binary
/// search to pull only the visible rows (never scans the whole document linearly; spec §6.6).
#[derive(Clone, Debug, Default)]
pub struct GutterMarks {
    marks: Vec<(LogicalLine, GutterMark)>,
}

impl GutterMarks {
    #[must_use]
    pub fn new() -> GutterMarks {
        GutterMarks::default()
    }

    /// Replaces the mark sequence. The input may be in any order.
    pub fn set(&mut self, mut marks: Vec<(LogicalLine, GutterMark)>) {
        marks.retain(|(_, m)| !m.is_empty());
        marks.sort_by_key(|(line, _)| *line);
        marks.dedup_by_key(|(line, _)| *line);
        self.marks = marks;
    }

    pub fn clear(&mut self) {
        self.marks.clear();
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.marks.is_empty()
    }

    /// The mark for the given logical line. O(log n).
    #[must_use]
    pub fn get(&self, line: LogicalLine) -> Option<&GutterMark> {
        let idx = self.marks.binary_search_by_key(&line, |(l, _)| *l).ok()?;
        self.marks.get(idx).map(|(_, m)| m)
    }
}

/// Kind of mark drawn in the Overview (minimap) (E-9).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash, PartialOrd, Ord)]
pub enum OverviewMarkKind {
    /// Changed line
    Change,
    /// Search hit
    SearchHit,
    /// Caret position (frontmost)
    Caret,
}

/// A single mark drawn in the Overview (E-9). Tied to a display row.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct OverviewMark {
    pub row: LayoutRow,
    pub kind: OverviewMarkKind,
}

/// The set of Overview marks (E-9).
///
/// Held sorted by ascending kind → ascending row. Because it is sorted by kind, drawing
/// just draws from the start in order and "the caret ends up frontmost".
#[derive(Clone, Debug, Default)]
pub struct OverviewMarks {
    marks: Vec<OverviewMark>,
}

impl OverviewMarks {
    #[must_use]
    pub fn new() -> OverviewMarks {
        OverviewMarks::default()
    }

    pub fn set(&mut self, mut marks: Vec<OverviewMark>) {
        marks.sort_by_key(|m| (m.kind, m.row));
        marks.dedup();
        self.marks = marks;
    }

    pub fn clear(&mut self) {
        self.marks.clear();
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.marks.is_empty()
    }

    /// Marks in draw order (back → front).
    pub fn iter(&self) -> impl Iterator<Item = &OverviewMark> + '_ {
        self.marks.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gutter_marks_lookup_is_sorted_and_deduped() {
        let mut m = GutterMarks::new();
        m.set(vec![
            (
                LogicalLine(5),
                GutterMark {
                    bookmark: true,
                    ..GutterMark::default()
                },
            ),
            (LogicalLine(1), GutterMark::default()), // empty → dropped
            (
                LogicalLine(3),
                GutterMark {
                    change: Some(ChangeKind::Unsaved),
                    ..GutterMark::default()
                },
            ),
        ]);
        assert!(m.get(LogicalLine(1)).is_none());
        assert_eq!(
            m.get(LogicalLine(3)).and_then(|g| g.change),
            Some(ChangeKind::Unsaved)
        );
        assert!(m.get(LogicalLine(5)).is_some_and(|g| g.bookmark));
        assert!(m.get(LogicalLine(4)).is_none());
    }

    #[test]
    fn overview_marks_draw_caret_last() {
        let mut m = OverviewMarks::new();
        m.set(vec![
            OverviewMark {
                row: LayoutRow(9),
                kind: OverviewMarkKind::Caret,
            },
            OverviewMark {
                row: LayoutRow(2),
                kind: OverviewMarkKind::SearchHit,
            },
            OverviewMark {
                row: LayoutRow(1),
                kind: OverviewMarkKind::Change,
            },
        ]);
        let kinds: Vec<_> = m.iter().map(|x| x.kind).collect();
        assert_eq!(
            kinds,
            vec![
                OverviewMarkKind::Change,
                OverviewMarkKind::SearchHit,
                OverviewMarkKind::Caret
            ]
        );
    }
}
