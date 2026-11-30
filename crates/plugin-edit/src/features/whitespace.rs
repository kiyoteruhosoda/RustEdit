//! Draws tabs, full-width spaces and, on request, line endings.

use std::sync::Arc;

use desk_shell::{Cx, Event, Plugin, PluginInfo};
use edicore_render::sources::{
    ControlCharOptions, ControlCharSource, LineBreakInfo, SearchHit, SearchHitSource,
};
use edicore_text::ByteOffset;
use edicore_text::{Document, LogicalLine};

use crate::document::TextDocument;
use crate::shared::Shared;
use crate::target::rgba;

const ID: &str = "whitespace";
/// Line-break marks need one lookup per line on every edit.
const MAX_LINES_FOR_BREAKS: u32 = 200_000;

pub struct WhitespacePlugin {
    shared: Shared,
    source: Option<Arc<ControlCharSource>>,
    /// Background under control characters and under bytes that did not
    /// decode (shown as `�`). Positions found by scanning the text.
    controls: Option<Arc<SearchHitSource>>,
    invalid: Option<Arc<SearchHitSource>>,
    /// The shell's setting, as last told.
    display: desk_shell::Display,
}

/// Tabs, line endings, spaces and control characters: there to be found, not
/// to be read, so well below the text (the owner asked for about `#333` on
/// the dark screen). Raised just enough to stay visible on the current line,
/// where the paper band and the current-line tint add up.
fn mark_color(dark: bool) -> edicore_render::Rgba {
    if dark {
        edicore_render::Rgba::rgb(0x4A, 0x5F, 0x7A)
    } else {
        edicore_render::Rgba::rgb(0x9A, 0xA8, 0x9E)
    }
}

impl WhitespacePlugin {
    pub fn new(shared: Shared) -> Self {
        Self {
            shared,
            source: None,
            controls: None,
            invalid: None,
            display: desk_shell::Display::default(),
        }
    }

    fn options(&self) -> ControlCharOptions {
        ControlCharOptions {
            show_tab: true,
            show_full_space: true,
            show_half_space: self.display.whitespace,
            show_line_break: self.display.line_endings,
            show_eof: false,
        }
    }

    fn sync_marks(&self, cx: &mut Cx<'_>) {
        let (Some(controls), Some(invalid)) = (&self.controls, &self.invalid) else {
            return;
        };
        let doc = cx.document::<TextDocument>();
        let (found_controls, found_invalid) = match doc {
            Some(doc) if self.display.control_chars || self.display.invalid_bytes => {
                find_marks(doc.view().document())
            }
            _ => (Vec::new(), Vec::new()),
        };
        controls.set_hits(if self.display.control_chars {
            found_controls
        } else {
            Vec::new()
        });
        invalid.set_hits(if self.display.invalid_bytes {
            found_invalid
        } else {
            Vec::new()
        });
    }

    fn sync_breaks(&self, cx: &mut Cx<'_>) {
        self.sync_marks(cx);
        let Some(source) = &self.source else { return };
        source.set_options(self.options());
        if !self.display.line_endings {
            return;
        }
        if let Some(doc) = cx.document::<TextDocument>() {
            source.set_line_breaks(line_breaks(doc.view().document()));
        }
    }
}

/// Control characters (but not tab) and replacement characters, by line.
pub fn find_marks(doc: &Document) -> (Vec<SearchHit>, Vec<SearchHit>) {
    let mut controls = Vec::new();
    let mut invalid = Vec::new();
    if doc.line_count() > MAX_LINES_FOR_BREAKS {
        return (controls, invalid);
    }
    for index in 0..doc.line_count() {
        let line: String = doc.line(LogicalLine(index)).into();
        for (at, ch) in line.char_indices() {
            let hit = || SearchHit {
                line: LogicalLine(index),
                bytes: ByteOffset(at as u32)..ByteOffset((at + ch.len_utf8()) as u32),
            };
            if ch == '\u{FFFD}' {
                invalid.push(hit());
            } else if ch != '\t' && crate::target::control_picture(ch).is_some() {
                controls.push(hit());
            }
        }
    }
    (controls, invalid)
}

fn line_breaks(doc: &Document) -> LineBreakInfo {
    if doc.line_count() > MAX_LINES_FOR_BREAKS {
        return LineBreakInfo::new(Vec::new());
    }
    LineBreakInfo::new(
        (0..doc.line_count())
            .map(|i| doc.line_break(LogicalLine(i)))
            .collect(),
    )
}

impl Plugin for WhitespacePlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: ID,
            name: "Invisible characters",
            description: "Draws what View ▸ Show whitespace, line endings, control characters and invalid bytes ask for in text. Tabs and full-width spaces are always marked.",
            default_enabled: true,
            required: false,
        }
    }

    fn on_disable(&mut self, _cx: &mut Cx<'_>) {
        self.source = None;
        self.controls = None;
        self.invalid = None;
        self.shared.borrow_mut().set_sources(ID, Vec::new());
    }

    fn on_event(&mut self, event: Event, cx: &mut Cx<'_>) {
        match event {
            Event::ThemeChanged { dark } => {
                let palette = desk_ui::Palette::of(dark);
                let source = Arc::new(ControlCharSource::new(mark_color(dark), self.options()));
                let controls = Arc::new(SearchHitSource::new(rgba(
                    palette.ground.lerp_to_gamma(palette.warn, 0.30),
                )));
                let invalid = Arc::new(SearchHitSource::new(rgba(
                    palette.ground.lerp_to_gamma(palette.error, 0.35),
                )));
                self.source = Some(source.clone());
                self.controls = Some(controls.clone());
                self.invalid = Some(invalid.clone());
                self.shared
                    .borrow_mut()
                    .set_sources(ID, vec![source, controls, invalid]);
                self.sync_breaks(cx);
            }
            Event::DisplayChanged(display) => {
                self.display = display;
                self.shared.borrow_mut().display = display;
                self.sync_breaks(cx);
            }
            Event::Edited | Event::ActiveDocumentChanged => self.sync_breaks(cx),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controls_and_invalid_bytes_are_found_but_tabs_are_not() {
        let doc = Document::from_text("a\u{0}b\tc\u{1B}\n\u{FFFD}ok");
        let (controls, invalid) = find_marks(&doc);
        let at = |h: &SearchHit| (h.line.0, h.bytes.start.0);
        assert_eq!(
            controls.iter().map(at).collect::<Vec<_>>(),
            [(0, 1), (0, 5)]
        );
        assert_eq!(invalid.iter().map(at).collect::<Vec<_>>(), [(1, 0)]);
    }
}
