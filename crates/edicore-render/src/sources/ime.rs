//! Virtual overlay for the IME composition string (spec §8.2 / E-4).
//!
//! # Policy
//!
//! The composition string is **never put into `Document`** (spec §4.4 / §8.2).
//! Fragments of an in-progress composition do not leak into the Undo history, and
//! syntax analysis and search never see unconfirmed text. Instead, this source draws
//! it as "a virtual string that occupies columns".
//!
//! Snapshots are non-destructive, so the existing body text after the composition
//! string is still drawn at its original position (some editors push the body text
//! aside, but that needs the layout to be rebuilt, which would relayout every row on
//! every conversion). Instead of pushing it aside, the background of the column range
//! occupied by the composition string is filled to hide the body text.
//!
//! # Layers
//!
//! - layer 2: background of the focused clause (inverted)
//! - layer-3 glyphs cannot be emitted, so the composition string is drawn directly by
//!   the shell layer as [`ImeSource::composition_run`]
//! - layer 4: underline per clause (solid / double / dotted)
//! - layer 5: marker at the caret position within the composition

use std::ops::Range;

use edicore_layout::{Column, LayoutPos, LayoutRow, LayoutSnapshot};

use super::VersionedState;
use crate::decoration::{Decoration, DecorationSource};
use crate::geometry::Rgba;
use crate::style::{ImeClauseKind, OverlayKind, SpanShape, TextStyle};

/// One clause of the composition string (spec §8.2).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ImeClause {
    /// Byte range within the composition string
    pub bytes: Range<u32>,
    pub kind: ImeClauseKind,
}

/// Composition state (spec §8.2).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ImeComposition {
    /// Start of the composition (layout position on the confirmed body text)
    pub origin: LayoutPos,
    /// The composition string itself (never enters Document)
    pub text: String,
    /// Clause boundaries. If empty, the whole string is treated as one clause (`Input`)
    pub clauses: Vec<ImeClause>,
    /// Caret position within the composition string (bytes)
    pub caret_byte: u32,
}

impl ImeComposition {
    /// Total columns of the composition string.
    #[must_use]
    pub fn width_cols(&self, ambiguous: edicore_layout::AmbiguousWidth, tab_width: u32) -> u32 {
        edicore_layout::str_columns(&self.text, self.origin.col.0, tab_width, ambiguous)
    }

    /// Byte position within the composition string → column relative to the start.
    fn rel_col(&self, byte: u32, ambiguous: edicore_layout::AmbiguousWidth, tab_width: u32) -> u32 {
        let byte = (byte as usize).min(self.text.len());
        let mut end = byte;
        while end > 0 && !self.text.is_char_boundary(end) {
            end -= 1;
        }
        edicore_layout::str_columns(&self.text[..end], self.origin.col.0, tab_width, ambiguous)
    }

    /// The effective clauses. If `clauses` is empty, returns the whole string as one clause.
    fn effective_clauses(&self) -> Vec<ImeClause> {
        if self.clauses.is_empty() {
            return vec![ImeClause {
                bytes: 0..u32::try_from(self.text.len()).unwrap_or(0),
                kind: ImeClauseKind::Input,
            }];
        }
        self.clauses.clone()
    }
}

/// Virtual overlay for the IME composition string.
pub struct ImeSource {
    state: VersionedState<Option<ImeComposition>>,
    /// Background of the columns the composition string occupies (hides the body below)
    background: Rgba,
    /// Background of the focused clause
    target_background: Rgba,
    /// Clause underline color
    underline: Rgba,
    layer: u8,
}

impl ImeSource {
    /// A source that draws backgrounds and underlines (layer-2 backgrounds + layer-4
    /// underlines).
    ///
    /// Each source has one layer, so register two: one for backgrounds, one for underlines.
    #[must_use]
    pub fn backgrounds(background: Rgba, target_background: Rgba) -> ImeSource {
        ImeSource {
            state: VersionedState::new(None),
            background,
            target_background,
            underline: Rgba::rgb(0, 0, 0),
            layer: crate::decoration::layer::SELECTION,
        }
    }

    /// A source that draws clause underlines and the caret marker.
    #[must_use]
    pub fn underlines(underline: Rgba) -> ImeSource {
        ImeSource {
            state: VersionedState::new(None),
            background: Rgba::new(0, 0, 0, 0),
            target_background: Rgba::new(0, 0, 0, 0),
            underline,
            layer: crate::decoration::layer::UNDERLAY,
        }
    }

    /// Starts / updates / ends the composition (`None` ends it).
    pub fn set_composition(&self, composition: Option<ImeComposition>) {
        self.state.set_if_changed(composition);
    }

    /// The current composition state.
    #[must_use]
    pub fn composition(&self) -> Option<ImeComposition> {
        self.state.get().flatten()
    }

    /// The composition string and its draw origin (for the shell layer to draw as glyphs).
    ///
    /// The renderer draws layer-3 glyphs from the `LayoutSnapshot`, so only the
    /// composition string, which is not in the snapshot, is drawn directly by the shell.
    #[must_use]
    pub fn composition_run(&self) -> Option<(LayoutPos, String)> {
        self.state
            .get()
            .flatten()
            .map(|c| (c.origin, c.text.clone()))
    }

    /// The caret position at which the candidate window should be placed (spec §8.2).
    ///
    /// Call `ImmSetCandidateWindow` only when the caret moves.
    #[must_use]
    pub fn caret_pos(&self, snap: &LayoutSnapshot) -> Option<LayoutPos> {
        let c = self.state.get().flatten()?;
        let cfg = snap.config();
        Some(LayoutPos {
            row: c.origin.row,
            col: Column(c.rel_col(c.caret_byte, cfg.ambiguous, cfg.tab_width)),
        })
    }
}

impl DecorationSource for ImeSource {
    fn layer(&self) -> u8 {
        self.layer
    }

    fn collect(&self, snap: &LayoutSnapshot, rows: Range<LayoutRow>, out: &mut Vec<Decoration>) {
        let Some(Some(c)) = self.state.get() else {
            return;
        };
        if c.origin.row < rows.start || c.origin.row >= rows.end {
            return;
        }
        let cfg = snap.config();
        let (ambiguous, tab_width) = (cfg.ambiguous, cfg.tab_width);
        let row = c.origin.row;
        let start_col = c.origin.col;
        let total = c.width_cols(ambiguous, tab_width);

        if self.layer == crate::decoration::layer::SELECTION {
            // Fill the columns the composition string occupies, hiding the body below
            if total > 0 {
                out.push(Decoration::span(
                    row,
                    start_col..Column(start_col.0 + total),
                    TextStyle {
                        bg: Some(self.background),
                        ..TextStyle::default()
                    },
                ));
            }
            // Inverted background for the focused clause
            for clause in c.effective_clauses() {
                if !clause.kind.is_target() {
                    continue;
                }
                let c0 = start_col.0 + c.rel_col(clause.bytes.start, ambiguous, tab_width);
                let c1 = start_col.0 + c.rel_col(clause.bytes.end, ambiguous, tab_width);
                if c0 < c1 {
                    out.push(Decoration::span(
                        row,
                        Column(c0)..Column(c1),
                        TextStyle {
                            bg: Some(self.target_background),
                            ..TextStyle::default()
                        },
                    ));
                }
            }
            return;
        }

        // Underline kind per clause (spec §8.2)
        for clause in c.effective_clauses() {
            let c0 = start_col.0 + c.rel_col(clause.bytes.start, ambiguous, tab_width);
            let c1 = start_col.0 + c.rel_col(clause.bytes.end, ambiguous, tab_width);
            if c0 >= c1 {
                continue;
            }
            out.push(Decoration::shaped_span(
                row,
                Column(c0)..Column(c1),
                TextStyle {
                    fg: Some(self.underline),
                    decoration: clause.kind.decoration(),
                    ..TextStyle::default()
                },
                SpanShape::Fill,
            ));
        }

        // Caret within the composition
        let caret_col = start_col.0 + c.rel_col(c.caret_byte, ambiguous, tab_width);
        out.push(Decoration::Overlay {
            row,
            col: Column(caret_col),
            kind: OverlayKind::ImeComposition {
                kind: c
                    .effective_clauses()
                    .iter()
                    .find(|cl| cl.kind.is_target())
                    .map_or(ImeClauseKind::Input, |cl| cl.kind),
            },
        });
    }

    fn version(&self) -> u64 {
        self.state.version()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::TextDecoration;
    use edicore_layout::{Document, FontMetrics, LayoutConfig, LayoutEngine};

    fn snap() -> std::sync::Arc<LayoutSnapshot> {
        let doc = Document::from_text("abcdefgh\nxyz\n");
        LayoutEngine::new(LayoutConfig::default(), FontMetrics::headless()).rebuild_all(&doc)
    }

    fn composition() -> ImeComposition {
        // "にほんご" (4 full-width chars = 8 columns); the last 2 chars are the focused clause
        ImeComposition {
            origin: LayoutPos {
                row: LayoutRow(0),
                col: Column(2),
            },
            text: "にほんご".to_owned(),
            clauses: vec![
                ImeClause {
                    bytes: 0..6,
                    kind: ImeClauseKind::Converted,
                },
                ImeClause {
                    bytes: 6..12,
                    kind: ImeClauseKind::TargetConverted,
                },
            ],
            caret_byte: 12,
        }
    }

    /// The composition string occupies columns and a background hiding the body below
    /// appears (spec §8.2).
    #[test]
    fn composition_occupies_columns() {
        let snap = snap();
        let src = ImeSource::backgrounds(Rgba::rgb(255, 255, 255), Rgba::rgb(200, 200, 255));
        src.set_composition(Some(composition()));
        let mut out = Vec::new();
        src.collect(&snap, LayoutRow(0)..LayoutRow(2), &mut out);

        // Whole background (columns 2..10) + focused-clause background (columns 6..10)
        assert_eq!(out.len(), 2);
        let Decoration::Span { cols, .. } = &out[0] else {
            panic!("Span");
        };
        assert_eq!(cols.clone(), Column(2)..Column(10));
        let Decoration::Span { cols, .. } = &out[1] else {
            panic!("Span");
        };
        assert_eq!(cols.clone(), Column(6)..Column(10));
    }

    /// The underline kind changes per clause (spec §8.2).
    #[test]
    fn clauses_get_distinct_underlines() {
        let snap = snap();
        let src = ImeSource::underlines(Rgba::rgb(0, 0, 0));
        src.set_composition(Some(composition()));
        let mut out = Vec::new();
        src.collect(&snap, LayoutRow(0)..LayoutRow(2), &mut out);

        let decorations: Vec<TextDecoration> = out
            .iter()
            .filter_map(|d| match d {
                Decoration::Span { style, .. } => Some(style.decoration),
                _ => None,
            })
            .collect();
        assert_eq!(
            decorations,
            vec![TextDecoration::Underline, TextDecoration::DoubleUnderline]
        );
        // The caret overlay comes last
        assert!(matches!(
            out.last(),
            Some(Decoration::Overlay {
                kind: OverlayKind::ImeComposition { .. },
                ..
            })
        ));
    }

    #[test]
    fn caret_follows_composition_byte() {
        let snap = snap();
        let src = ImeSource::underlines(Rgba::rgb(0, 0, 0));
        let mut c = composition();
        c.caret_byte = 6; // After the 2nd char = 4 columns in
        src.set_composition(Some(c));
        assert_eq!(
            src.caret_pos(&snap),
            Some(LayoutPos {
                row: LayoutRow(0),
                col: Column(4)
            })
        );
    }

    #[test]
    fn no_composition_emits_nothing() {
        let snap = snap();
        let src = ImeSource::underlines(Rgba::rgb(0, 0, 0));
        let mut out = Vec::new();
        src.collect(&snap, LayoutRow(0)..LayoutRow(2), &mut out);
        assert!(out.is_empty());
        assert!(src.composition_run().is_none());
    }

    #[test]
    fn empty_clauses_default_to_single_input_clause() {
        let snap = snap();
        let src = ImeSource::underlines(Rgba::rgb(0, 0, 0));
        src.set_composition(Some(ImeComposition {
            origin: LayoutPos {
                row: LayoutRow(0),
                col: Column(0),
            },
            text: "abc".to_owned(),
            clauses: Vec::new(),
            caret_byte: 3,
        }));
        let mut out = Vec::new();
        src.collect(&snap, LayoutRow(0)..LayoutRow(2), &mut out);
        let Decoration::Span { style, cols, .. } = &out[0] else {
            panic!("Span");
        };
        assert_eq!(cols.clone(), Column(0)..Column(3));
        assert_eq!(style.decoration, TextDecoration::DottedUnderline);
    }
}
