//! Caret (layer 5; spec §9.4).
//!
//! The system caret is not used (spec §8.5). Supports multiple carets.
//! Blink on/off is internal state of this source; the renderer is not involved.
//! A blink redraw marks only the caret rectangle dirty (`Invalidation::Rect`).

use std::ops::Range;

use edicore_layout::{LayoutPos, LayoutRow, LayoutSnapshot};

use super::VersionedState;
use crate::decoration::{layer, Decoration, DecorationSource};
use crate::style::OverlayKind;

/// A single caret.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Caret {
    pub pos: LayoutPos,
    /// The primary uses the normal color, secondaries a dimmed color
    pub primary: bool,
    /// Overwrite mode: a rectangle of the width of the character under it × line height
    pub overwrite: bool,
}

/// Caret drawing.
pub struct CaretSource {
    state: VersionedState<CaretState>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct CaretState {
    carets: Vec<Caret>,
    /// Visible phase of the blink
    blink_visible: bool,
}

impl Default for CaretSource {
    fn default() -> Self {
        Self::new()
    }
}

impl CaretSource {
    #[must_use]
    pub fn new() -> CaretSource {
        CaretSource {
            state: VersionedState::new(CaretState {
                carets: Vec::new(),
                blink_visible: true,
            }),
        }
    }

    pub fn set_carets(&self, carets: Vec<Caret>) {
        self.state.update(|s| {
            s.carets = carets;
            s.blink_visible = true; // Always shown right after moving
            true
        });
    }

    /// Toggle from the blink timer (spec §8.5).
    pub fn set_blink_visible(&self, visible: bool) {
        self.state.update(|s| {
            if s.blink_visible == visible {
                return false;
            }
            s.blink_visible = visible;
            true
        });
    }

    /// Position of the primary caret (for the Overview mark; E-9).
    #[must_use]
    pub fn primary_pos(&self) -> Option<LayoutPos> {
        self.state
            .with(|s| s.carets.iter().find(|c| c.primary).map(|c| c.pos))
            .flatten()
    }
}

impl DecorationSource for CaretSource {
    fn layer(&self) -> u8 {
        layer::OVERLAY
    }

    fn collect(&self, _snap: &LayoutSnapshot, rows: Range<LayoutRow>, out: &mut Vec<Decoration>) {
        self.state.with(|s| {
            if !s.blink_visible {
                return;
            }
            for caret in &s.carets {
                if caret.pos.row >= rows.start && caret.pos.row < rows.end {
                    out.push(Decoration::Overlay {
                        row: caret.pos.row,
                        col: caret.pos.col,
                        kind: OverlayKind::Caret {
                            primary: caret.primary,
                            overwrite: caret.overwrite,
                        },
                    });
                }
            }
        });
    }

    fn version(&self) -> u64 {
        self.state.version()
    }
}
