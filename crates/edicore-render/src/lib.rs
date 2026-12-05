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

// Test code is outside the coding rules (the rules check requires this exact list).
#![cfg_attr(
    test,
    allow(
        clippy::too_many_lines,
        clippy::excessive_nesting,
        clippy::too_many_arguments,
        clippy::fn_params_excessive_bools,
        clippy::struct_excessive_bools,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::print_stdout,
        clippy::print_stderr
    )
)]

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
