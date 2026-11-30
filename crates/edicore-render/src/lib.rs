//! # edicore-render — Render layer
//!
//! The `RenderTarget` trait, layer compositing and decoration resolution (spec §6).
//!
//! This crate does not know about the `windows` crate (spec §2.2). In tests,
//! [`RecordingTarget`] is plugged in so that the sequence of draw commands can be
//! compared with snapshot tests. This is how rendering-stability regressions are
//! detected (spec §6.5 / §11.1).
//!
//! Design principles:
//! - P2. No references while drawing: drawing reads only the immutable `LayoutSnapshot`
//! - P3. Integer grid: pixel coordinates are always integers
//! - P4. Feature-agnostic: the renderer does not know what decorations "mean"; it only
//!   interprets the three kinds of `Decoration`

mod decoration;
mod geometry;
mod invalidation;
mod marks;
mod renderer;
pub mod sources;
mod style;
mod target;
mod viewport;

pub use decoration::{layer, Decoration, DecorationSource, LAYER_COUNT};
pub use geometry::{ClientPos, LineKind, PixelPos, PixelRect, Rgba};
pub use invalidation::{
    FullRedrawReason, Invalidation, InvalidationSet, RegionKind, ScrollPlan, ScrollShift,
};
pub use marks::{
    ChangeKind, FoldState, GutterMark, GutterMarks, OverviewMark, OverviewMarkKind, OverviewMarks,
};
pub use renderer::{FrameParams, Renderer, Theme};
pub use style::{
    ControlSymbol, FontWeight, ImeClauseKind, LineStyle, OverlayKind, SpanShape, TextDecoration,
    TextStyle,
};
pub use target::{DrawCommand, GlyphRun, RecordedRun, RecordingTarget, RenderTarget};
pub use viewport::{gutter_width_for, Viewport};

pub use edicore_layout::{
    Affinity, Column, FontMetrics, LayoutConfig, LayoutPos, LayoutRow, LayoutSnapshot, LineLayout,
    RowLayout, RowRef,
};
pub use edicore_text::{ByteOffset, LineBreak, LogicalLine, LogicalPos};
