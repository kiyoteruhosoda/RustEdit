//! Bands every few lines, as on line-printer paper, for following a long line
//! across the window. Tied to the line number so they travel with the text.

use std::ops::Range;
use std::sync::Arc;

use desk_shell::{Cx, Event, Plugin, PluginInfo};
use edicore_layout::{LayoutRow, LayoutSnapshot};
use edicore_render::{Decoration, DecorationSource, LineStyle, Rgba, layer};

use crate::shared::Shared;
use crate::target::rgba;

const ID: &str = "paper-bands";
const BAND_LINES: u32 = 3;

pub fn is_banded(line: u32) -> bool {
    (line / BAND_LINES) % 2 == 1
}

struct BandSource {
    color: Rgba,
}

impl DecorationSource for BandSource {
    fn layer(&self) -> u8 {
        layer::LINE_BACKGROUND
    }

    fn collect(&self, snap: &LayoutSnapshot, rows: Range<LayoutRow>, out: &mut Vec<Decoration>) {
        let first = rows.start.0;
        for (offset, row) in snap.iter_rows_in(rows).enumerate() {
            if is_banded(row.source.0) {
                out.push(Decoration::Line {
                    row: LayoutRow(first + offset as u32),
                    style: LineStyle {
                        bg: Some(self.color),
                        underline: None,
                    },
                });
            }
        }
    }

    fn version(&self) -> u64 {
        0
    }
}

pub struct PaperBandsPlugin {
    shared: Shared,
}

impl PaperBandsPlugin {
    pub fn new(shared: Shared) -> Self {
        Self { shared }
    }
}

impl Plugin for PaperBandsPlugin {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: ID,
            name: "Paper bands",
            description: "Shades every other group of three lines.",
            default_enabled: true,
            required: false,
        }
    }

    fn on_disable(&mut self, _cx: &mut Cx<'_>) {
        self.shared.borrow_mut().set_sources(ID, Vec::new());
    }

    fn on_event(&mut self, event: Event, _cx: &mut Cx<'_>) {
        if let Event::ThemeChanged { dark } = event {
            let color = rgba(desk_ui::Palette::of(dark).band);
            self.shared
                .borrow_mut()
                .set_sources(ID, vec![Arc::new(BandSource { color })]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bands_come_in_groups_of_three() {
        let bands: Vec<bool> = (0..7).map(is_banded).collect();
        assert_eq!(bands, [false, false, false, true, true, true, false]);
    }
}
