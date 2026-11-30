//! Font stacks.
//!
//! Log text mixes Latin and Japanese, and columns only line up if a CJK glyph
//! is exactly two Latin cells wide. Iosevka Term's advance is 0.5 em for every
//! glyph (plain Iosevka draws arrows a full em wide) and egui draws every font
//! at the same em size, so any CJK font behind it in the stack lands on the
//! grid. DejaVu used to sit first, at 0.6 em, and could not.

use egui::{FontData, FontDefinitions, FontFamily};
use std::path::Path;
use std::sync::Arc;

use crate::theme::{DISPLAY_FAMILY, STRONG_FAMILY};

const MONO: &[u8] = include_bytes!("../../../assets/fonts/IosevkaMono-Regular.ttf");
const UI: &[u8] = include_bytes!("../../../assets/fonts/IosevkaAile-Regular.ttf");
const UI_STRONG: &[u8] = include_bytes!("../../../assets/fonts/IosevkaAile-SemiBold.ttf");
/// Covers whatever the subsetted Iosevka does not (⤧ and friends).
const SYMBOLS: &[u8] = include_bytes!("../../../assets/fonts/DejaVuSansMono.ttf");

/// Replaceable by packagers without recompiling.
const BUNDLED_CJK: &str = "assets/fonts/NotoSansJP-Regular.ttf";

/// CJK for log text. The first ones were drawn to sit on a half-width grid.
const MONO_CJK_PATHS: &[&str] = &[
    "C:/Windows/Fonts/BIZ-UDGothicR.ttc",
    "C:/Windows/Fonts/msgothic.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
    "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
];

/// CJK for labels.
const UI_CJK_PATHS: &[&str] = &[
    "C:/Windows/Fonts/YuGothM.ttc",
    "C:/Windows/Fonts/meiryo.ttc",
    "C:/Windows/Fonts/msgothic.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
    "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
];

fn read_first(paths: &[&str]) -> Option<Vec<u8>> {
    paths.iter().find_map(|p| std::fs::read(p).ok())
}

/// Which faces the app is drawn in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FontChoice {
    /// What VS Code uses on Windows: Consolas for text, Segoe UI around it.
    /// Both come with Windows; elsewhere this falls back to [`Self::Bundled`].
    #[default]
    VsCode,
    /// Iosevka, built in: narrow, and half an em wide so Japanese lines up
    /// on exactly two columns.
    Bundled,
}

const VSCODE_MONO: &[&str] = &["C:/Windows/Fonts/consola.ttf"];
const VSCODE_UI: &[&str] = &["C:/Windows/Fonts/segoeui.ttf"];
const VSCODE_STRONG: &[&str] = &[
    "C:/Windows/Fonts/seguisb.ttf",
    "C:/Windows/Fonts/segoeui.ttf",
];

/// The first of `paths` that can be read.
fn first_readable(paths: &[&str]) -> Option<Vec<u8>> {
    read_first(paths)
}

pub fn install(ctx: &egui::Context, choice: FontChoice) {
    ctx.set_fonts(definitions(choice, Path::new(BUNDLED_CJK)));
}

/// The font stacks, every face centred in its row (see `centred`).
fn definitions(choice: FontChoice, bundled_cjk: &Path) -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    // egui's own glyph fonts, kept as the last resort for icons and emoji.
    let fallback_mono = defs
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default();
    let fallback_ui = defs
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();

    let mut add = |name: &str, data: FontData| -> String {
        defs.font_data.insert(name.to_owned(), Arc::new(data));
        name.to_owned()
    };

    // Each face falls back on its own: a machine without Segoe UI still gets
    // Consolas if it has that.
    let system = |paths: &[&str]| match choice {
        FontChoice::VsCode => first_readable(paths),
        FontChoice::Bundled => None,
    };
    let mono = match system(VSCODE_MONO) {
        Some(bytes) => add("consolas", centred(bytes, LATIN_PROBES)),
        None => add("iosevka-term", centred(MONO.to_vec(), LATIN_PROBES)),
    };
    let ui = match system(VSCODE_UI) {
        Some(bytes) => add("segoe-ui", centred(bytes, LATIN_PROBES)),
        None => add("iosevka-aile", centred(UI.to_vec(), LATIN_PROBES)),
    };
    let strong = match system(VSCODE_STRONG) {
        Some(bytes) => add("segoe-ui-semibold", centred(bytes, LATIN_PROBES)),
        None => add(
            "iosevka-aile-semibold",
            centred(UI_STRONG.to_vec(), LATIN_PROBES),
        ),
    };
    let symbols = add("dejavu-mono", centred(SYMBOLS.to_vec(), SYMBOL_PROBES));
    let mono_cjk = read_first(MONO_CJK_PATHS).map(|b| add("cjk-mono", centred(b, CJK_PROBES)));
    let ui_cjk = read_first(UI_CJK_PATHS).map(|b| add("cjk-ui", centred(b, CJK_PROBES)));
    let bundled_cjk = std::fs::read(bundled_cjk)
        .ok()
        .map(|b| add("cjk-bundled", centred(b, CJK_PROBES)));
    // Toolbar icons: right after the UI face, which has none of these.
    let icons = add(
        "phosphor",
        centred(
            egui_phosphor::Variant::Regular.font_data().font.to_vec(),
            ICON_PROBES,
        ),
    );

    let stack = |first: &String, cjk: &Option<String>, rest: &[String]| -> Vec<String> {
        std::iter::once(first)
            .chain(cjk)
            .chain(&bundled_cjk)
            .chain(std::iter::once(&symbols))
            .chain(rest)
            .cloned()
            .collect()
    };

    let mono_stack = stack(&mono, &mono_cjk, &fallback_mono);
    let mut ui_stack = stack(&ui, &ui_cjk, &fallback_ui);
    ui_stack.insert(1, icons);
    let strong_stack = stack(&strong, &ui_cjk, &fallback_ui);
    // Headings are the UI face in its heavier weight, nothing of their own.
    let display_stack = strong_stack.clone();

    defs.families.insert(FontFamily::Monospace, mono_stack);
    defs.families.insert(FontFamily::Proportional, ui_stack);
    defs.families
        .insert(FontFamily::Name(STRONG_FAMILY.into()), strong_stack);
    defs.families
        .insert(FontFamily::Name(DISPLAY_FAMILY.into()), display_stack);
    defs
}

/// Whose middles count as a face's middle. For Latin, between the capitals'
/// and the lower case's, so "Find", "AB" and "ab" all look level.
const LATIN_PROBES: &[char] = &['H', 'x'];
const CJK_PROBES: &[char] = &['国', 'あ'];
const SYMBOL_PROBES: &[char] = &['◆', '→'];
const ICON_PROBES: &[&str] = &[
    egui_phosphor::regular::GEAR,
    egui_phosphor::regular::FLOPPY_DISK,
    egui_phosphor::regular::MAGNIFYING_GLASS,
];

/// What of a face egui's layout uses, as fractions of the size it is drawn
/// at (ab_glyph scales a face so ascent − descent is that size).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Vertical {
    /// Top of the row to the baseline.
    ascent: f32,
    /// The row: ascent − descent + line gap.
    height: f32,
    /// The middle of the probes' outlines, above the baseline.
    middle: f32,
}

fn vertical(bytes: &[u8], probes: &[char]) -> Option<Vertical> {
    use ab_glyph::{Font, FontRef};
    // Index 0 of a collection (.ttc) is the face read for text.
    let font = FontRef::try_from_slice_and_index(bytes, 0).ok()?;
    let (ascent, descent, gap) = (
        font.ascent_unscaled(),
        font.descent_unscaled(),
        font.line_gap_unscaled(),
    );
    let span = ascent - descent;
    if span <= 0.0 {
        return None;
    }
    // Font units, y up from the baseline.
    let middles: Vec<f32> = probes
        .iter()
        .filter_map(|&c| {
            let id = font.glyph_id(c);
            (id.0 != 0).then_some(())?;
            let bounds = font.outline(id)?.bounds;
            Some((bounds.min.y + bounds.max.y) / 2.0)
        })
        .collect();
    if middles.is_empty() {
        return None;
    }
    let middle = middles.iter().sum::<f32>() / middles.len() as f32;
    Some(Vertical {
        ascent: ascent / span,
        height: (span + gap) / span,
        middle: middle / span,
    })
}

/// How far down, as a fraction of the size, to draw a face so the middle
/// of its glyphs is the middle of the row.
///
/// Every face's own ascent puts its baseline: a face with room above for
/// accents drew its letters high in the row, and so did every button,
/// menu, tab and the text, since widgets centre the row, not the ink.
/// egui also centres a fallback face's row in the first face's row
/// (epaint `text_layout`), which cancels out of this: the shift depends on
/// the face alone, wherever in a stack it stands.
fn centre_shift(face: Vertical) -> f32 {
    face.middle + 0.5 * face.height - face.ascent
}

/// `bytes` with its glyphs moved onto the middle of the row. Only the
/// drawing moves: rows, widths and the grid stay.
fn centred(bytes: Vec<u8>, probes: &[impl Probe]) -> FontData {
    let chars: Vec<char> = probes.iter().filter_map(Probe::char).collect();
    let shift = vertical(&bytes, &chars).map_or(0.0, centre_shift);
    let mut data = FontData::from_owned(bytes);
    data.tweak.y_offset_factor = shift;
    data
}

/// A glyph to measure: a character, or an icon given as its one-character
/// string.
trait Probe {
    fn char(&self) -> Option<char>;
}

impl Probe for char {
    fn char(&self) -> Option<char> {
        Some(*self)
    }
}

impl Probe for &str {
    fn char(&self) -> Option<char> {
        self.chars().next()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ab_glyph::{Font, FontRef};

    /// The contract everything else rests on: one CJK cell (a full em) is
    /// exactly two Latin cells, markers included.
    #[test]
    fn every_log_glyph_is_half_an_em_wide() {
        let font = FontRef::try_from_slice(MONO).expect("bundled font parses");
        let em = font.units_per_em().expect("scalable font");
        for ch in ['M', 'i', '0', '.', '→', '␣', '↵', '◆', '⚠'] {
            let advance = font.h_advance_unscaled(font.glyph_id(ch));
            assert_eq!(advance / em, 0.5, "{ch} is not half an em");
        }
    }

    fn bundled_cjk_path() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts/NotoSansJP-Regular.ttf")
    }

    /// Lays `text` out with egui itself and gives, for each character, how
    /// far the middle of its ink is below the middle of the row, in points.
    fn ink_offsets(defs: FontDefinitions, font: egui::FontId, text: &str) -> Vec<(char, f32)> {
        let ctx = egui::Context::default();
        ctx.set_fonts(defs);
        // Fonts set now take effect on the next frame.
        let _ = ctx.run(egui::RawInput::default(), |_| {});
        let galley = ctx.fonts(|f| f.layout_no_wrap(text.to_owned(), font, egui::Color32::WHITE));
        let row = &galley.rows[0];
        let row_middle = (row.rect.min.y + row.rect.max.y) / 2.0;
        row.glyphs
            .iter()
            .filter(|g| g.uv_rect.size.y > 0.0)
            .map(|g| {
                let top = g.pos.y + g.uv_rect.offset.y;
                let middle = top + g.uv_rect.size.y / 2.0;
                (g.chr, middle - row_middle)
            })
            .collect()
    }

    /// The middle of each kind of glyph, Latin capitals and lower case
    /// together, Japanese, icons, is the middle of the row, give or take a
    /// pixel of rounding: buttons, menus, tabs and text then look level.
    fn assert_centred(choice: FontChoice) {
        let icon = egui_phosphor::regular::GEAR;
        for size in [12.0, 14.0, 17.0] {
            for font in [
                egui::FontId::proportional(size),
                egui::FontId::monospace(size),
            ] {
                let text = format!("Hx国あ{icon}");
                let offsets = ink_offsets(
                    definitions(choice, &bundled_cjk_path()),
                    font.clone(),
                    &text,
                );
                let of = |c: char| offsets.iter().find(|(g, _)| *g == c).map(|(_, o)| *o);
                let latin = (of('H').unwrap() + of('x').unwrap()) / 2.0;
                assert!(latin.abs() <= 1.0, "{choice:?} {font:?}: Latin {latin:+.2}");
                for c in ['国', 'あ'] {
                    let o = of(c).unwrap();
                    assert!(o.abs() <= 1.5, "{choice:?} {font:?}: {c} {o:+.2}");
                }
                if font.family == egui::FontFamily::Proportional {
                    let o = of(icon.chars().next().unwrap()).unwrap();
                    assert!(o.abs() <= 1.5, "{choice:?} {font:?}: icon {o:+.2}");
                }
            }
        }
    }

    #[test]
    fn bundled_faces_are_centred_in_their_rows() {
        assert_centred(FontChoice::Bundled);
    }

    /// On Windows, the faces the app uses by default: Consolas, Segoe UI
    /// and the system's Japanese.
    #[test]
    fn system_faces_are_centred_in_their_rows() {
        assert_centred(FontChoice::VsCode);
    }

    #[test]
    fn a_face_that_cannot_be_read_is_left_where_it_is() {
        let data = centred(b"not a font".to_vec(), LATIN_PROBES);
        assert_eq!(data.tweak.y_offset_factor, 0.0);
    }

    #[test]
    fn every_bundled_font_has_the_symbols_the_ui_draws() {
        for bytes in [MONO, UI, UI_STRONG] {
            let font = FontRef::try_from_slice(bytes).expect("bundled font parses");
            for ch in ['◆', '◇', '✕', '⚠', '→', '←', '⟳', '…', '‹', '›'] {
                assert_ne!(font.glyph_id(ch).0, 0, "{ch} is missing");
            }
        }
    }
}
