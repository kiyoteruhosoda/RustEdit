//! Underlines the line the caret is on, as Sakura Editor does by default.
//!
//! No tint: the paper bands are painted after it and hid it on every banded
//! line, so the current line looked different on plain lines only, and on the
//! light theme a tinted plain line looked like a band. An underline reads the
//! same on every line, banded or not, light or dark.

use std::sync::Arc;

use desk_shell::{Cx, Event, Plugin, PluginInfo};
use edicore_render::sources::ActiveLineUnderlineSource;
use edicore_render::{LineKind, Rgba};

use crate::document::TextDocument;
use crate::shared::Shared;

const ID: &str = "active-line";

pub struct ActiveLinePlugin {
    shared: Shared,
    underline: Option<Arc<ActiveLineUnderlineSource>>,
}

/// A plain, strong blue on the light theme (Sakura's own default) and a
/// bright one on the dark theme: the line has to be found at a glance.
fn underline_color(dark: bool) -> Rgba {
    if dark {
        Rgba::rgb(0x4D, 0xA6, 0xFF)
    } else {
        Rgba::rgb(0x00, 0x00, 0xFF)
    }
}

impl ActiveLinePlugin {
    pub fn new(shared: Shared) -> Self {
        Self {
            shared,
            underline: None,
        }
    }
}

impl Plugin for ActiveLinePlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: ID,
            name: "Current line",
            description: "Underlines the line the caret is on.",
            default_enabled: true,
            required: false,
        }
    }

    fn on_disable(&mut self, _cx: &mut Cx<'_>) {
        self.underline = None;
        self.shared.borrow_mut().set_sources(ID, Vec::new());
    }

    fn on_event(&mut self, event: Event, cx: &mut Cx<'_>) {
        match event {
            Event::ThemeChanged { dark } => {
                let underline = Arc::new(ActiveLineUnderlineSource::new(
                    underline_color(dark),
                    LineKind::Solid,
                ));
                self.underline = Some(underline.clone());
                self.shared.borrow_mut().set_sources(ID, vec![underline]);
            }
            Event::CursorMoved
            | Event::ActiveDocumentChanged
            | Event::Edited
            | Event::DisplayChanged(_) => {
                // The row the caret is on: a wrapped line is underlined where
                // the caret is, not under every piece of it.
                let row = cx
                    .document::<TextDocument>()
                    .map(|doc| doc.view().caret_layout_pos().row);
                if let Some(underline) = &self.underline {
                    underline.set_row(row);
                }
            }
            Event::Saved => {}
        }
    }
}
