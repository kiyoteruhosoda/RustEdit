//! Colours timestamps and severity levels in `.log` files, on a worker thread.

use std::path::Path;
use std::sync::Arc;

use desk_shell::{Cx, Event, Plugin, PluginInfo};
use edicore_render::TextStyle;
use edicore_render::sources::{HighlightMap, HighlightMapSource};
use edicore_syntax::{HighlightWorker, LogTokenizer, TokenKind, TokenTheme};

use crate::document::TextDocument;
use crate::shared::Shared;
use crate::target::rgba;

const ID: &str = "log-syntax";

pub fn looks_like_a_log(path: Option<&Path>) -> bool {
    path.and_then(Path::extension)
        .is_some_and(|e| e.eq_ignore_ascii_case("log"))
}

pub struct LogSyntaxPlugin {
    shared: Shared,
    sink: Option<Arc<HighlightMapSource>>,
    worker: Option<HighlightWorker>,
}

impl LogSyntaxPlugin {
    pub fn new(shared: Shared) -> Self {
        Self {
            shared,
            sink: None,
            worker: None,
        }
    }

    fn request(&self, cx: &mut Cx<'_>) {
        let is_log = looks_like_a_log(cx.document_path());
        let (Some(worker), Some(sink)) = (&self.worker, &self.sink) else {
            return;
        };
        match cx.document::<TextDocument>() {
            Some(doc) if is_log => {
                let document = doc.view().document();
                worker.request(Arc::from(document.to_string()), document.version());
            }
            _ => sink.replace(Arc::new(HighlightMap::new())),
        }
    }
}

impl Plugin for LogSyntaxPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: ID,
            name: "Log colours",
            description: "Colours timestamps and severity levels in .log files.",
            default_enabled: true,
            required: false,
        }
    }

    fn on_disable(&mut self, _cx: &mut Cx<'_>) {
        self.worker = None;
        self.sink = None;
        self.shared.borrow_mut().set_sources(ID, Vec::new());
    }

    fn on_event(&mut self, event: Event, cx: &mut Cx<'_>) {
        match event {
            Event::ThemeChanged { dark } => {
                let palette = desk_ui::Palette::of(dark);
                let style = |color| TextStyle {
                    fg: Some(rgba(color)),
                    ..TextStyle::default()
                };
                let mut theme = TokenTheme::new();
                theme.set(TokenKind::LogLevelError, style(palette.error));
                theme.set(TokenKind::LogLevelWarn, style(palette.warn));
                theme.set(TokenKind::LogLevelInfo, style(palette.ok));
                theme.set(TokenKind::Timestamp, style(palette.ink_dim));
                let sink = Arc::new(HighlightMapSource::new());
                self.worker = Some(HighlightWorker::spawn(
                    Box::new(LogTokenizer::new()),
                    Arc::clone(&sink),
                    theme,
                ));
                self.sink = Some(sink.clone());
                self.shared.borrow_mut().set_sources(ID, vec![sink]);
                self.request(cx);
            }
            Event::Edited | Event::ActiveDocumentChanged => self.request(cx),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_log_files_are_coloured() {
        assert!(looks_like_a_log(Some(Path::new("/var/app.LOG"))));
        assert!(!looks_like_a_log(Some(Path::new("notes.txt"))));
        assert!(!looks_like_a_log(None));
    }
}
