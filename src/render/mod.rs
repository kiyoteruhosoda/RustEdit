//! Presentation Context (DDD Bounded Context).
//!
//! Responsible for converting line text for display in the UI. It does not depend on the
//! actual decoding or search, and lets the display strategy be swapped via `LineRenderStrategy`.

pub mod byte_renderer;
pub mod render_span;

use byte_renderer::{ByteRenderer, DefaultRenderer};
use render_span::{RenderConfig, RenderSpan};

/// Primary polymorphism axis for presentation.
pub trait LineRenderStrategy: Send + Sync {
    fn render_line(&self, line: &str, config: &RenderConfig) -> Vec<RenderSpan>;
}

/// Default presentation strategy backed by `ByteRenderer`.
pub struct DefaultLineRenderStrategy<R: ByteRenderer> {
    renderer: R,
}

impl<R: ByteRenderer> DefaultLineRenderStrategy<R> {
    pub fn new(renderer: R) -> Self {
        Self { renderer }
    }
}

impl<R: ByteRenderer> LineRenderStrategy for DefaultLineRenderStrategy<R> {
    fn render_line(&self, line: &str, config: &RenderConfig) -> Vec<RenderSpan> {
        self.renderer.render(line, config)
    }
}

impl Default for DefaultLineRenderStrategy<DefaultRenderer> {
    fn default() -> Self {
        Self {
            renderer: DefaultRenderer,
        }
    }
}
