use crate::app::TableSelection;

pub trait SelectionPolicy {
    fn on_cell_click(
        &self,
        current: Option<TableSelection>,
        row: usize,
        col: usize,
        shift: bool,
    ) -> TableSelection;
    fn on_row_click(
        &self,
        current: Option<TableSelection>,
        row: usize,
        c_max: usize,
        shift: bool,
    ) -> TableSelection;
    fn on_column_click(
        &self,
        current: Option<TableSelection>,
        col: usize,
        r_max: usize,
        shift: bool,
    ) -> TableSelection;
}

pub struct RectSelectionPolicy;

impl SelectionPolicy for RectSelectionPolicy {
    fn on_cell_click(
        &self,
        current: Option<TableSelection>,
        row: usize,
        col: usize,
        shift: bool,
    ) -> TableSelection {
        if shift {
            let anchor = current.map(|s| (s.r0, s.c0)).unwrap_or((row, col));
            TableSelection::from_corners(anchor, (row, col))
        } else {
            TableSelection::single(row, col)
        }
    }

    fn on_row_click(
        &self,
        current: Option<TableSelection>,
        row: usize,
        c_max: usize,
        shift: bool,
    ) -> TableSelection {
        if shift {
            if let Some(prev) = current {
                TableSelection {
                    r0: prev.r0.min(row),
                    r1: prev.r1.max(row),
                    c0: 0,
                    c1: c_max,
                }
            } else {
                TableSelection::row(row, c_max)
            }
        } else {
            TableSelection::row(row, c_max)
        }
    }

    fn on_column_click(
        &self,
        current: Option<TableSelection>,
        col: usize,
        r_max: usize,
        shift: bool,
    ) -> TableSelection {
        if shift {
            if let Some(prev) = current {
                TableSelection {
                    r0: 0,
                    r1: r_max,
                    c0: prev.c0.min(col),
                    c1: prev.c1.max(col),
                }
            } else {
                TableSelection::column(col, r_max)
            }
        } else {
            TableSelection::column(col, r_max)
        }
    }
}
