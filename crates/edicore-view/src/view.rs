//! The View layer itself — caret, editing, selection, clipboard (spec §12 M4/M5).

use std::sync::Arc;

use edicore_layout::{
    Affinity, CharIndex, Column, Document, FontMetrics, LayoutConfig, LayoutEngine, LayoutPos,
    LayoutRow, LayoutSnapshot, LogicalPos,
};
use edicore_render::{
    ClientPos, FullRedrawReason, Invalidation, InvalidationSet, RegionKind, Viewport,
};
use edicore_text::{ByteOffset, LogicalLine};

use crate::caret::{pos_le, pos_min_max, Caret};
use crate::clipboard::{Clipboard, ClipboardError};
use crate::command::{CommandOutcome, DeleteUnit, Motion, ViewCommand};
use crate::word::{next_word_boundary, prev_word_boundary, word_range_at};

mod editing;
mod movement;
mod scrolling;

/// A View operation failure.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ViewError {
    Clipboard(ClipboardError),
}

impl std::fmt::Display for ViewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ViewError::Clipboard(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ViewError {}

/// The View for a minimal practical editor (spec §12 M4/M5).
///
/// Responsible for making "open, edit, select, copy/paste, save" work.
/// It knows nothing of key input or mouse messages and accepts only [`ViewCommand`]s.
pub struct EditorView {
    doc: Document,
    engine: LayoutEngine,
    snapshot: Arc<LayoutSnapshot>,
    viewport: Viewport,
    /// Carets. The first is the primary (one caret in the first version, per spec §13 #4)
    carets: Vec<Caret>,
    overwrite: bool,
    invalidation: InvalidationSet,
    /// Set by a click on the line numbers: the line a drag selects whole lines from.
    line_drag: Option<LogicalLine>,
}

impl EditorView {
    /// A view of an empty document.
    #[must_use]
    pub fn new(config: LayoutConfig, metrics: FontMetrics, viewport: Viewport) -> EditorView {
        EditorView::with_document(Document::new(), config, metrics, viewport)
    }

    /// Creates a view from an existing document.
    #[must_use]
    pub fn with_document(
        doc: Document,
        config: LayoutConfig,
        metrics: FontMetrics,
        viewport: Viewport,
    ) -> EditorView {
        let mut engine = LayoutEngine::new(config, metrics);
        let snapshot = engine.rebuild_all(&doc);
        let mut view = EditorView {
            doc,
            engine,
            snapshot,
            viewport,
            carets: vec![Caret::at(LogicalPos {
                line: LogicalLine(0),
                byte: ByteOffset(0),
            })],
            overwrite: false,
            invalidation: InvalidationSet::new(),
            line_drag: None,
        };
        view.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
        view
    }

    #[must_use]
    pub fn document(&self) -> &Document {
        &self.doc
    }

    #[must_use]
    pub fn snapshot(&self) -> &Arc<LayoutSnapshot> {
        &self.snapshot
    }

    #[must_use]
    pub fn viewport(&self) -> &Viewport {
        &self.viewport
    }

    #[must_use]
    pub fn overwrite(&self) -> bool {
        self.overwrite
    }

    /// The primary caret.
    #[must_use]
    pub fn caret(&self) -> Caret {
        self.carets
            .first()
            .copied()
            .unwrap_or(Caret::at(LogicalPos {
                line: LogicalLine(0),
                byte: ByteOffset(0),
            }))
    }

    /// All carets.
    #[must_use]
    pub fn carets(&self) -> &[Caret] {
        &self.carets
    }

    /// Layout position of the primary caret.
    #[must_use]
    pub fn caret_layout_pos(&self) -> LayoutPos {
        self.caret().layout_pos(&self.snapshot)
    }

    /// Selection of the primary caret (normalized).
    #[must_use]
    pub fn selection(&self) -> Option<(LogicalPos, LogicalPos)> {
        self.caret().selection()
    }

    /// Text of the selection.
    #[must_use]
    pub fn selected_text(&self) -> Option<String> {
        let (start, end) = self.selection()?;
        Some(self.text_between(start, end))
    }

    /// Takes the accumulated invalidated regions (taking them clears them).
    pub fn take_invalidation(&mut self) -> InvalidationSet {
        std::mem::take(&mut self.invalidation)
    }

    /// Adds an invalidated region.
    pub fn invalidate(&mut self, inv: Invalidation) {
        self.invalidation.push(inv);
    }

    /// Resize the viewport (spec §5.2 / E-12).
    ///
    /// Safe to call every frame with the same size: it also catches what
    /// changes the room for text without the window changing size — a font
    /// size (character width) or a line count needing another gutter digit —
    /// so `WrapMode::WindowWidth` always wraps at the right edge. While
    /// wrapping, horizontal scroll stays at 0.
    pub fn resize(&mut self, width: i32, height: i32) -> CommandOutcome {
        let gutter =
            edicore_render::gutter_width_for(self.doc.line_count(), self.viewport.metrics, 3);
        let mut probe = self.viewport;
        probe.width = width;
        probe.height = height;
        probe.gutter_width = gutter;
        if self.viewport.width == width
            && self.viewport.height == height
            && self.viewport.gutter_width == gutter
            && self.engine.config().window_columns == probe.visible_column_capacity().max(2)
        {
            return CommandOutcome::default();
        }
        self.viewport.width = width;
        self.viewport.height = height;
        self.viewport.gutter_width = gutter;
        let columns = self.viewport.visible_column_capacity();
        if let Some(snap) = self.engine.set_window_columns(&self.doc, columns) {
            self.snapshot = snap;
        }
        if self.engine.config().is_wrapped() {
            // No horizontal scrolling while wrapping (spec §5.2)
            self.viewport.scroll_col = 0;
        }
        self.clamp_scroll();
        self.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
        CommandOutcome {
            scrolled: true,
            ..CommandOutcome::default()
        }
    }

    /// Font / DPI change (spec §8.3).
    pub fn set_metrics(&mut self, metrics: FontMetrics) {
        if self.viewport.metrics == metrics {
            return;
        }
        self.viewport.metrics = metrics;
        // Hidden (0) stays hidden even when the font changes
        if self.viewport.ruler_height > 0 {
            self.viewport.ruler_height = metrics.line_height;
        }
        self.engine.set_metrics(metrics);
        self.snapshot = self.engine.rebuild_all(&self.doc);
        self.invalidate(Invalidation::All(FullRedrawReason::MetricsChanged));
    }

    /// Makes the next input start a new Undo group (on save).
    pub fn break_undo_group(&mut self) {
        self.doc.break_undo_group();
    }

    /// Line ending used for subsequent newline inserts. The text itself is converted with
    /// `replace_range`.
    pub fn set_line_endings(&mut self, policy: edicore_text::LineEndingPolicy) {
        self.doc.set_line_endings(policy);
    }

    /// Toggles the ruler display (spec §9.6).
    pub fn set_ruler_visible(&mut self, visible: bool) {
        let height = if visible {
            self.viewport.metrics.line_height
        } else {
            0
        };
        if self.viewport.ruler_height != height {
            self.viewport.ruler_height = height;
            self.clamp_scroll();
            self.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
        }
    }

    /// Changes the layout config (wrapping, tab width, etc.).
    pub fn set_layout_config(&mut self, config: LayoutConfig) {
        if *self.engine.config() == config {
            return;
        }
        self.engine.set_config(config);
        self.snapshot = self.engine.rebuild_all(&self.doc);
        self.clamp_scroll();
        self.invalidate(Invalidation::All(FullRedrawReason::LayoutRebuilt));
    }
}
