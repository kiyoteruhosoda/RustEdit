//! The look of the whole application: one palette per theme, and the egui
//! style derived from it. Every colour in `ui/` comes from here, so a theme
//! switch reaches all of it and a contrast mistake is caught by the tests at
//! the bottom of this file rather than by squinting.
//!
//! Dark is "cyanotype": saturated blueprint blue rather than neutral grey.
//! Light is "greenbar": line-printer paper. Both share the amber a search hit
//! has always been in this app, so a hit reads the same in either theme.

use egui::{Color32, CornerRadius, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle, Vec2};

/// Family holding the semibold UI face. egui has no font weights, so a
/// heavier weight has to be a family of its own.
pub const STRONG_FAMILY: &str = "ui-strong";
/// Family holding the slab face used for headings.
/// Headings and titles. The same face as [`STRONG_FAMILY`].
pub const DISPLAY_FAMILY: &str = "display";

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    /// Behind the log text.
    pub ground: Color32,
    /// Every other group of lines, for following a long line across the
    /// window.
    pub band: Color32,
    /// Panels and bars around the log.
    pub panel: Color32,
    /// Buttons, inputs and other things that sit on a panel.
    pub raised: Color32,
    pub rule: Color32,
    pub ink: Color32,
    /// Line numbers, labels, anything secondary. Still readable.
    pub ink_dim: Color32,
    pub accent: Color32,
    /// Text on a solid `accent` fill.
    pub on_accent: Color32,
    pub hit: Color32,
    /// Text on a solid `hit` fill.
    pub on_hit: Color32,
    pub mark: Color32,
    pub warn: Color32,
    pub error: Color32,
    pub ok: Color32,
    /// Opacity of a search hit laid under the text.
    hit_alpha: u8,
    /// Opacity of a standing highlight laid under the text.
    pattern_alpha: u8,
}

pub const CYANOTYPE: Palette = Palette {
    dark: true,
    ground: rgb(0x0F2138),
    band: rgb(0x142A44),
    panel: rgb(0x172C47),
    raised: rgb(0x223C5D),
    rule: rgb(0x2F4A6C),
    ink: rgb(0xDCE6F2),
    ink_dim: rgb(0x9DB2CB),
    accent: rgb(0x7CCBEF),
    on_accent: rgb(0x08233A),
    hit: rgb(0xFFC53D),
    on_hit: rgb(0x2A1C00),
    mark: rgb(0xFF8FB3),
    warn: rgb(0xFFB454),
    error: rgb(0xFF8E80),
    ok: rgb(0x86DDA9),
    hit_alpha: 95,
    pattern_alpha: 80,
};

pub const GREENBAR: Palette = Palette {
    dark: false,
    ground: rgb(0xFCFDFA),
    band: rgb(0xECF4E8),
    panel: rgb(0xF1F4ED),
    raised: rgb(0xE1E8DC),
    rule: rgb(0xC3CFBD),
    ink: rgb(0x17261F),
    ink_dim: rgb(0x4F6358),
    accent: rgb(0x0A5F80),
    on_accent: rgb(0xFFFFFF),
    hit: rgb(0xF5B301),
    on_hit: rgb(0x2A1C00),
    mark: rgb(0xC2185B),
    warn: rgb(0x8F5400),
    error: rgb(0xB3261E),
    ok: rgb(0x1E7A4C),
    hit_alpha: 130,
    pattern_alpha: 120,
};

impl Palette {
    pub fn of(dark_mode: bool) -> &'static Palette {
        if dark_mode { &CYANOTYPE } else { &GREENBAR }
    }

    pub fn current(ctx: &egui::Context) -> &'static Palette {
        Self::of(ctx.global_style().visuals.dark_mode)
    }

    pub fn for_ui(ui: &egui::Ui) -> &'static Palette {
        Self::of(ui.visuals().dark_mode)
    }

    /// Fill behind a search hit other than the current one.
    pub fn hit_fill(&self) -> Color32 {
        with_alpha(self.hit, self.hit_alpha)
    }

    /// Fill behind a slice of a line holding non-printable bytes.
    pub fn hidden_byte_fill(&self) -> Color32 {
        with_alpha(self.error, self.pattern_alpha)
    }

    /// Fill behind a standing highlight in the given palette slot.
    pub fn pattern_fill(&self, (r, g, b): (u8, u8, u8)) -> Color32 {
        with_alpha(Color32::from_rgb(r, g, b), self.pattern_alpha)
    }

    /// Fill of a selected table cell or log row.
    pub fn selection_fill(&self) -> Color32 {
        with_alpha(self.accent, if self.dark { 48 } else { 36 })
    }
}

/// `color` at the given opacity, blended the way the screen will blend it.
///
/// Not `from_rgba_unmultiplied`: that one multiplies in linear space, which
/// comes out far brighter than the opacity suggests once the renderer blends
/// in gamma space — enough to make text on a highlight unreadable.
pub fn with_alpha(color: Color32, alpha: u8) -> Color32 {
    color.gamma_multiply_u8(alpha)
}

/// Push the font sizes, spacing and colours of both themes into the context,
/// then select the theme.
///
/// Both styles are always written: egui keeps one per theme, and writing only
/// the active one is how the font size used to be lost on a theme switch.
pub fn apply(ctx: &egui::Context, font_size: f32, theme: egui::ThemePreference) {
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        configure(style, &CYANOTYPE, font_size);
    });
    ctx.style_mut_of(egui::Theme::Light, |style| {
        configure(style, &GREENBAR, font_size);
    });
    ctx.set_theme(theme);
}

/// Background colours for standing highlight patterns (R-8): eight slots,
/// laid under the text at low opacity, chosen to stay distinguishable on both
/// a dark and a light ground.
pub const HIGHLIGHT_PALETTE: [(u8, u8, u8); 8] = [
    (255, 235, 120), // yellow
    (140, 220, 160), // green
    (150, 200, 255), // blue
    (240, 160, 200), // pink
    (255, 190, 120), // orange
    (200, 170, 255), // violet
    (150, 225, 225), // teal
    (215, 215, 215), // grey
];

/// The one strongest button in a group.
pub fn primary_button(ui: &egui::Ui, label: &str) -> egui::Button<'static> {
    let p = Palette::for_ui(ui);
    egui::Button::new(egui::RichText::new(label.to_string()).color(p.on_accent)).fill(p.accent)
}

fn configure(style: &mut egui::Style, p: &Palette, size: f32) {
    style.text_styles = [
        (
            TextStyle::Small,
            FontId::new((size * 0.85).max(9.0), FontFamily::Proportional),
        ),
        (TextStyle::Body, FontId::new(size, FontFamily::Proportional)),
        (
            TextStyle::Button,
            FontId::new(size, FontFamily::Proportional),
        ),
        (
            TextStyle::Heading,
            FontId::new(size * 1.2, FontFamily::Name(DISPLAY_FAMILY.into())),
        ),
        (
            TextStyle::Monospace,
            FontId::new(size, FontFamily::Monospace),
        ),
    ]
    .into();

    let spacing = &mut style.spacing;
    spacing.item_spacing = Vec2::new(6.0, 5.0);
    spacing.button_padding = Vec2::new(8.0, 3.0);
    spacing.interact_size.y = (size + 9.0).max(20.0);
    spacing.window_margin = Margin::same(14);
    spacing.menu_margin = Margin::same(5);
    spacing.indent = 14.0;
    // Floating: a bar that takes up no room lets the log reach the overview
    // rail, and the rail already says where you are.
    spacing.scroll = egui::style::ScrollStyle::floating();
    spacing.scroll.dormant_handle_opacity = 0.35;

    style.visuals = visuals(p);
}

fn visuals(p: &Palette) -> egui::Visuals {
    let mut v = if p.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    let radius = CornerRadius::same(3);
    let widget = |fill: Color32, stroke: Stroke, fg: Color32| egui::style::WidgetVisuals {
        bg_fill: fill,
        weak_bg_fill: fill,
        bg_stroke: stroke,
        corner_radius: radius,
        fg_stroke: Stroke::new(1.0_f32, fg),
        expansion: 0.0,
    };
    let hover_fill = p.raised.lerp_to_gamma(p.accent, 0.18);
    let press_fill = p.raised.lerp_to_gamma(p.accent, 0.32);

    v.widgets.noninteractive = widget(p.panel, Stroke::new(1.0_f32, p.rule), p.ink);
    v.widgets.inactive = widget(p.raised, Stroke::NONE, p.ink);
    v.widgets.hovered = widget(hover_fill, Stroke::new(1.0_f32, p.accent), p.ink);
    v.widgets.active = widget(press_fill, Stroke::new(1.0_f32, p.accent), p.ink);
    v.widgets.open = widget(hover_fill, Stroke::new(1.0_f32, p.rule), p.ink);

    v.selection.bg_fill = p.selection_fill();
    v.selection.stroke = Stroke::new(1.0_f32, p.accent);
    v.hyperlink_color = p.accent;
    v.faint_bg_color = p.band;
    v.extreme_bg_color = p.ground;
    v.code.bg_color = p.raised;
    v.warn_fg_color = p.warn;
    v.error_fg_color = p.error;
    v.panel_fill = p.panel;
    v.window_fill = p.panel;
    v.window_stroke = Stroke::new(1.0_f32, p.rule);
    v.window_corner_radius = CornerRadius::same(5);
    v.menu_corner_radius = CornerRadius::same(4);
    v.window_highlight_topmost = false;
    let shadow = Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(if p.dark { 110 } else { 45 }),
    };
    v.window_shadow = shadow;
    v.popup_shadow = shadow;
    v.text_cursor.stroke = Stroke::new(2.0_f32, p.accent);
    v.grid.striped = false;
    v.table.striped = false;
    v
}

/// A small heading for a group of controls.
pub fn section_label(ui: &mut egui::Ui, text: &str) {
    let color = Palette::for_ui(ui).ink_dim;
    ui.label(
        egui::RichText::new(text)
            .family(FontFamily::Name(STRONG_FAMILY.into()))
            .color(color),
    );
}

/// `1234567` → `1,234,567`. Line counts in this app routinely reach nine
/// digits, where an unbroken run of digits cannot be read at a glance.
pub fn format_count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Keep both ends of a long file name, since rotated logs tend to differ only
/// at the end (`app.2026-11-02.log`).
pub fn shorten_middle(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars || max_chars < 3 {
        return text.to_string();
    }
    let keep = max_chars - 1;
    let tail = keep / 2;
    let head = keep - tail;
    let start: String = text.chars().take(head).collect();
    let end: String = text.chars().skip(count - tail).collect();
    format!("{start}…{end}")
}

/// `text` cut at the end, with "…", so that `measure` of it is at most
/// `width`. Measured rather than counted: a Japanese character is about as
/// wide as two Latin ones.
pub fn fit_width(text: &str, width: f32, measure: impl Fn(&str) -> f32) -> String {
    if measure(text) <= width {
        return text.to_string();
    }
    let ends: Vec<usize> = text.char_indices().map(|(i, _)| i).skip(1).collect();
    // The longest start that still fits with the ellipsis after it.
    let (mut lo, mut hi) = (0usize, ends.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if measure(&format!("{}…", &text[..ends[mid - 1]])) <= width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let start = if lo == 0 { "" } else { &text[..ends[lo - 1]] };
    format!("{}…", start.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Latin letters count 1, anything wider (Japanese) 2.
    fn cells(s: &str) -> f32 {
        s.chars()
            .map(|c| if c.is_ascii() { 1.0 } else { 2.0 })
            .sum()
    }

    #[test]
    fn fit_width_keeps_what_fits() {
        assert_eq!(fit_width("memo.txt", 10.0, cells), "memo.txt");
    }

    #[test]
    fn fit_width_cuts_the_end_with_an_ellipsis() {
        // "…" counts 2 here: 8 cells leave 6 for the text.
        assert_eq!(fit_width("abcdefghij", 8.0, cells), "abcdef…");
    }

    #[test]
    fn fit_width_measures_wide_characters_as_wide() {
        assert_eq!(fit_width("会議のメモと来週の予定", 8.0, cells), "会議の…");
        assert!(cells(&fit_width("会議のメモと来週の予定", 8.0, cells)) <= 8.0);
    }

    #[test]
    fn fit_width_leaves_at_least_the_ellipsis() {
        assert_eq!(fit_width("abcdef", 1.0, cells), "…");
    }

    fn luminance(c: Color32) -> f64 {
        let channel = |v: u8| {
            let v = v as f64 / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
    }

    fn contrast(a: Color32, b: Color32) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// `over` with `fill` composited on top of it.
    fn over(fill: Color32, under: Color32) -> Color32 {
        let a = fill.a() as f32 / 255.0;
        // `Color32` stores premultiplied channels.
        let mix = |f: u8, u: u8| (f as f32 + u as f32 * (1.0 - a)).round() as u8;
        Color32::from_rgb(
            mix(fill.r(), under.r()),
            mix(fill.g(), under.g()),
            mix(fill.b(), under.b()),
        )
    }

    #[test]
    fn text_is_readable_on_every_surface_in_both_themes() {
        for p in [&CYANOTYPE, &GREENBAR] {
            for surface in [p.ground, p.band, p.panel] {
                assert!(contrast(p.ink, surface) >= 7.0, "ink, dark={}", p.dark);
                assert!(contrast(p.ink_dim, surface) >= 4.5, "dim, dark={}", p.dark);
                for status in [p.accent, p.mark, p.warn, p.error, p.ok] {
                    assert!(
                        contrast(status, surface) >= 4.5,
                        "{status:?} on {surface:?}, dark={}",
                        p.dark
                    );
                }
            }
            assert!(contrast(p.ink, p.raised) >= 4.5, "ink on a button");
            assert!(contrast(p.on_hit, p.hit) >= 7.0, "text on the current hit");
            assert!(contrast(p.on_accent, p.accent) >= 4.5, "text on accent");
        }
    }

    #[test]
    fn log_text_stays_readable_over_every_highlight() {
        for p in [&CYANOTYPE, &GREENBAR] {
            let mut fills = vec![p.hit_fill(), p.hidden_byte_fill()];
            fills.extend(HIGHLIGHT_PALETTE.iter().map(|c| p.pattern_fill(*c)));
            for fill in fills {
                for surface in [p.ground, p.band] {
                    let shown = over(fill, surface);
                    assert!(
                        contrast(p.ink, shown) >= 4.5,
                        "{fill:?} over {surface:?}, dark={}",
                        p.dark
                    );
                }
            }
        }
    }

    #[test]
    fn apply_switches_the_theme_and_keeps_the_font_size_in_both() {
        let ctx = egui::Context::default();
        for theme in [
            egui::ThemePreference::Dark,
            egui::ThemePreference::Light,
            egui::ThemePreference::Dark,
        ] {
            apply(&ctx, 17.0, theme);
            assert_eq!(
                ctx.global_style().visuals.dark_mode,
                theme == egui::ThemePreference::Dark
            );
            for t in [egui::Theme::Dark, egui::Theme::Light] {
                let size = ctx.style_of(t).text_styles[&TextStyle::Body].size;
                assert_eq!(size, 17.0, "{t:?}");
            }
        }
    }

    #[test]
    fn counts_get_thousands_separators() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1000), "1,000");
        assert_eq!(format_count(8_432_101), "8,432,101");
    }

    #[test]
    fn long_names_keep_both_ends() {
        assert_eq!(shorten_middle("short.log", 20), "short.log");
        let s = shorten_middle("application-server.2026-11-02.log", 16);
        assert_eq!(s.chars().count(), 16);
        assert!(s.starts_with("applica"));
        assert!(s.ends_with("-02.log"));
    }
}
