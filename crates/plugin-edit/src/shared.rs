//! What the text documents and the features around them have in common: one
//! renderer, and the decorations and overview marks features have registered.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use desk_ui::theme::Palette;
use edicore_layout::{LayoutConfig, WrapMode};
use edicore_render::sources::{CaretSource, SelectionSource};
use edicore_render::{DecorationSource, Renderer, Rgba, Theme};

use crate::target::rgba;

pub type Shared = Rc<RefCell<EditShared>>;

/// The window option ([`desk_shell::WindowFlags`]) for wrapping long lines.
pub const WRAP_FLAG: &str = "edit.wrap";
type Source = Arc<dyn DecorationSource + Sync>;

pub struct EditShared {
    sources: Vec<(&'static str, Vec<Source>)>,
    marks: Vec<(&'static str, Vec<u32>)>,
    /// Rows marked per overview pixel. Only rebuilt when the marks or the
    /// strip's size change: a large result must not be walked every frame.
    bins: Arc<Vec<u32>>,
    bins_key: Option<(u64, usize, u32)>,
    marks_generation: u64,
    renderer: Option<Renderer>,
    pub selection: Arc<SelectionSource>,
    pub caret: Arc<CaretSource>,
    pub dark: bool,
    /// Wrapping in a window that has not chosen: the last choice made
    /// before this run. It stays put during the run, so a choice in one
    /// window does not change any other.
    pub wrap: bool,
    /// The last choice made in any window: the next run's `wrap`.
    pub last_wrap: bool,
    pub tab_width: u32,
    /// What to draw of the invisible characters (the shell's setting).
    pub display: desk_shell::Display,
    /// Lets commands that run outside a frame reach the clipboard.
    pub ctx: Option<egui::Context>,
    /// Untitled documents (by recovery id) that the open workspace keeps in
    /// its folder. Recovery leaves these alone: the workspace file is their
    /// copy, and a second one would bring them back twice.
    pub workspace_held: std::collections::HashSet<String>,
    /// The open workspace's folder, for features that start there (Find in
    /// files).
    pub workspace_root: Option<std::path::PathBuf>,
    /// A folder to search, asked for from the workspace tree: Find in files
    /// takes it when it next opens.
    pub grep_folder: Option<std::path::PathBuf>,
    /// How wide East Asian Ambiguous characters (`※`, `○`, `×`, `α`) are on
    /// the grid: as the editor's font draws them ([`EditShared::measure_ambiguous`]).
    pub ambiguous: edicore_layout::AmbiguousWidth,
    /// The monospace font stack `ambiguous` was measured for.
    ambiguous_fonts: Option<Vec<String>>,
}

impl EditShared {
    pub fn new() -> Shared {
        let palette = Palette::of(true);
        Rc::new(RefCell::new(EditShared {
            sources: Vec::new(),
            marks: Vec::new(),
            bins: Arc::new(Vec::new()),
            bins_key: None,
            marks_generation: 0,
            renderer: None,
            selection: Arc::new(SelectionSource::new(selection_color(palette))),
            caret: Arc::new(CaretSource::new()),
            dark: true,
            wrap: false,
            last_wrap: false,
            tab_width: 4,
            display: desk_shell::Display::default(),
            ctx: None,
            workspace_held: Default::default(),
            workspace_root: None,
            grep_folder: None,
            // Until measured: what the bundled Iosevka draws.
            ambiguous: edicore_layout::AmbiguousWidth::Half,
            ambiguous_fonts: None,
        }))
    }

    pub fn palette(&self) -> &'static Palette {
        Palette::of(self.dark)
    }

    /// Replace what a feature draws. An empty list removes it.
    pub fn set_sources(&mut self, id: &'static str, list: Vec<Source>) {
        self.sources.retain(|(owner, _)| *owner != id);
        if !list.is_empty() {
            self.sources.push((id, list));
        }
        self.renderer = None;
    }

    /// Replace what a feature marks on the overview: display rows, any order.
    pub fn set_marks(&mut self, id: &'static str, rows: Vec<u32>) {
        self.marks.retain(|(owner, _)| *owner != id);
        if !rows.is_empty() {
            self.marks.push((id, rows));
        }
        self.marks_generation = self.marks_generation.wrapping_add(1);
    }

    /// Marked rows per pixel of an overview `height` tall, for `total` rows.
    pub fn overview_bins(&mut self, height: usize, total: u32) -> Arc<Vec<u32>> {
        let key = (self.marks_generation, height, total);
        if self.bins_key != Some(key) {
            let rows = self.marks.iter().flat_map(|(_, m)| m.iter().copied());
            self.bins = Arc::new(bin_rows(rows, total, height));
            self.bins_key = Some(key);
        }
        Arc::clone(&self.bins)
    }

    pub fn set_dark(&mut self, dark: bool) {
        if self.dark != dark {
            self.dark = dark;
            self.selection = Arc::new(SelectionSource::new(selection_color(self.palette())));
            self.renderer = None;
        }
    }

    /// Whether long lines wrap in a window with these options.
    pub fn wraps_in(&self, window: &desk_shell::WindowFlags) -> bool {
        window.get(WRAP_FLAG).unwrap_or(self.wrap)
    }

    pub fn layout_config(&self, wrap: bool, window_columns: u32) -> LayoutConfig {
        LayoutConfig {
            wrap: if wrap {
                WrapMode::WindowWidth
            } else {
                WrapMode::NoWrap
            },
            tab_width: self.tab_width.max(1),
            ambiguous: self.ambiguous,
            window_columns,
            // Wrapped rows fill to the window's edge, as the owner asked.
            word_wrap: false,
        }
    }

    /// Measure which East Asian Ambiguous characters the editor's font
    /// draws full-width, when the font stack changed. A character the main
    /// font (Consolas) lacks is drawn by a Japanese fallback font, full-width
    /// (`※`); one it has keeps its narrow glyph (`×`). Counting either the
    /// other way would let the caret stop in the middle of a glyph and
    /// letters overlap.
    pub fn measure_ambiguous(&mut self, fonts: &egui::text::Fonts, font: &egui::FontId) {
        // The lock goes before measuring, which takes it again.
        let stack = fonts
            .lock()
            .fonts
            .definitions()
            .families
            .get(&font.family)
            .cloned()
            .unwrap_or_default();
        if self.ambiguous_fonts.as_ref() == Some(&stack) {
            return;
        }
        self.ambiguous = measured_ambiguous(|ch| fonts.glyph_width(font, ch));
        self.ambiguous_fonts = Some(stack);
    }

    /// The renderer, rebuilt if the set of sources or the theme changed.
    pub fn renderer(&mut self) -> &mut Renderer {
        if self.renderer.is_none() {
            let mut renderer = Renderer::new(render_theme(self.palette()));
            for (_, list) in &self.sources {
                for source in list {
                    renderer.add_source(Arc::clone(source));
                }
            }
            // Last within its layer: the selection has to stay visible on top
            // of a search hit, or stepping through hits shows no movement.
            renderer.add_source(Arc::clone(&self.selection) as Source);
            renderer.add_source(Arc::clone(&self.caret) as Source);
            self.renderer = Some(renderer);
        }
        match &mut self.renderer {
            Some(renderer) => renderer,
            None => unreachable!("set just above"),
        }
    }
}

/// Count `rows` into `bins` equal slices of `total` rows.
pub fn bin_rows(rows: impl Iterator<Item = u32>, total: u32, bins: usize) -> Vec<u32> {
    let mut out = vec![0u32; bins];
    if bins == 0 || total == 0 {
        return out;
    }
    for row in rows {
        let index = (u64::from(row) * bins as u64 / u64::from(total)) as usize;
        out[index.min(bins - 1)] += 1;
    }
    out
}

/// A solid colour standing in for "accent over the ground": the engine lays
/// selection under text as an opaque fill or with its own alpha.
fn selection_color(p: &Palette) -> Rgba {
    let blended = p
        .ground
        .lerp_to_gamma(p.accent, if p.dark { 0.30 } else { 0.22 });
    rgba(blended)
}

/// The palette translated into the engine's theme. Decoration colours that a
/// feature owns come from that feature.
pub fn render_theme(p: &Palette) -> Theme {
    let dim = rgba(p.ink_dim);
    Theme {
        background: rgba(p.ground),
        text: rgba(p.ink),
        gutter_bg: rgba(p.panel),
        gutter_fg: dim,
        gutter_active_fg: rgba(p.accent),
        gutter_change_unsaved: rgba(p.warn),
        gutter_change_saved: rgba(p.ok),
        gutter_bookmark: rgba(p.mark),
        gutter_fold: dim,
        truncation_marker: rgba(p.warn),
        ruler_bg: rgba(p.panel),
        ruler_fg: dim,
        ruler_marker: rgba(p.accent),
        ruler_selection: rgba(p.raised),
        overview_bg: rgba(p.panel),
        overview_thumb: Rgba::new(p.ink.r(), p.ink.g(), p.ink.b(), 45),
        overview_change: rgba(p.warn),
        overview_search: rgba(p.hit),
        overview_caret: rgba(p.accent),
        caret: rgba(p.ink),
        caret_secondary: dim,
        ime_underline: rgba(p.accent),
        bracket_match: rgba(p.ok),
    }
}

/// Which ambiguous characters are full-width, by the advance `width` gives
/// each: more than one and a half times a digit's.
pub fn measured_ambiguous(width: impl Fn(char) -> f32) -> edicore_layout::AmbiguousWidth {
    let cell = width('0');
    if !(cell.is_finite() && cell > 0.0) {
        return edicore_layout::AmbiguousWidth::Half;
    }
    let wide: Vec<char> = edicore_layout::ambiguous_chars()
        .filter(|&ch| width(ch) > cell * 1.5)
        .collect();
    edicore_layout::AmbiguousWidth::Measured(edicore_layout::WideAmbiguous::new(wide).intern())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_marked_row_lands_in_a_bin() {
        let bins = bin_rows([0, 0, 50, 99, 500].into_iter(), 100, 10);
        assert_eq!(bins.iter().sum::<u32>(), 5);
        assert_eq!(bins[0], 2);
        assert_eq!(bins[9], 2);
        assert!(bin_rows([1].into_iter(), 100, 0).is_empty());
        assert_eq!(bin_rows([1].into_iter(), 0, 3), [0, 0, 0]);
    }

    #[test]
    fn ambiguous_characters_are_as_wide_as_the_font_draws_them() {
        use edicore_layout::{AmbiguousWidth, char_columns};
        // A font that draws `※` and `○` across two cells, `×` in one.
        let ambiguous = measured_ambiguous(|ch| match ch {
            '※' | '○' => 14.0,
            _ => 7.0,
        });
        assert_eq!(char_columns('※', ambiguous), 2);
        assert_eq!(char_columns('○', ambiguous), 2);
        assert_eq!(char_columns('×', ambiguous), 1);
        assert_eq!(char_columns('a', ambiguous), 1);
        assert_eq!(char_columns('あ', ambiguous), 2);
        // A font that tells nothing leaves them half-width.
        assert_eq!(measured_ambiguous(|_| 0.0), AmbiguousWidth::Half);
    }

    #[test]
    fn the_layout_takes_the_measured_widths() {
        let shared = EditShared::new();
        shared.borrow_mut().ambiguous = measured_ambiguous(|ch| if ch == '※' { 14.0 } else { 7.0 });
        let config = shared.borrow().layout_config(false, 80);
        assert_eq!(edicore_layout::char_columns('※', config.ambiguous), 2);
        assert_eq!(
            edicore_layout::str_columns("※印", 0, 4, config.ambiguous),
            4
        );
    }
}
