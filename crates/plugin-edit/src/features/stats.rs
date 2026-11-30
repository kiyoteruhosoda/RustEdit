//! Size of the document and the selection, in the status bar.

use desk_shell::{Cx, Event, Plugin, PluginInfo};
use desk_ui::theme::format_count;

use crate::document::TextDocument;

#[derive(Default)]
pub struct StatsPlugin {
    selected_chars: usize,
}

impl StatsPlugin {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Plugin for StatsPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: "stats",
            name: "Document size",
            description: "Shows the number of lines, and how much is selected.",
            default_enabled: true,
            required: false,
        }
    }

    fn on_event(&mut self, event: Event, cx: &mut Cx<'_>) {
        if matches!(event, Event::CursorMoved | Event::ActiveDocumentChanged) {
            self.selected_chars = cx
                .document::<TextDocument>()
                .and_then(|doc| doc.view().selected_text())
                .map_or(0, |text| text.chars().count());
        }
    }

    fn status_text(&mut self, cx: &mut Cx<'_>) -> Option<String> {
        let selected = self.selected_chars;
        let doc = cx.document::<TextDocument>()?;
        let lines = doc.view().document().line_count();
        Some(if selected > 0 {
            format!("{} selected", format_count(selected as u64))
        } else if lines == 1 {
            "1 line".to_string()
        } else {
            format!("{} lines", format_count(u64::from(lines)))
        })
    }
}
