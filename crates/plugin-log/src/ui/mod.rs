pub use desk_ui::{fonts, theme};

pub mod chrome;
pub mod command_registry;
pub mod debug_window;
pub mod detail_window;
pub mod file_panel;
pub mod log_view;
pub mod presentation;
pub mod schema_panel;
pub mod search_panel;
pub mod settings_binding;
pub mod settings_window;
pub mod status_bar;
pub mod table_panel;
pub mod workspace_controller;

use crate::app::{BadgeDensity, BadgePalette, ViewSettings};
use egui::text::{LayoutJob, TextFormat};
use rust_log_view::render::byte_renderer::render_line;
use rust_log_view::render::render_span::{Color, RenderConfig, RenderSpan};

pub(crate) trait TokenStyler: Send + Sync {
    fn style_hex_badge(&self, hex: &str, color: &Color) -> TextFormat;
    fn is_hex_badge(&self, text: &str) -> bool {
        text.len() == 4
            && text.starts_with("\\x")
            && text.chars().skip(2).all(|c| c.is_ascii_hexdigit())
    }
}

pub(crate) struct DefaultTokenStyler;

impl TokenStyler for DefaultTokenStyler {
    fn style_hex_badge(&self, _hex: &str, color: &Color) -> TextFormat {
        TextFormat {
            font_id: egui::FontId::monospace(9.0),
            color: egui::Color32::from_rgb(30, 30, 30),
            background: span_color32(color),
            ..Default::default()
        }
    }
}

/// Height of one monospace text row plus the vertical padding every list
/// view in the app uses. THE single definition: jump-to-line offsets,
/// wrapped-mode virtualization spacers, and row rendering must all agree
/// on this value — a stale copy desynchronizes jump targets from the rows
/// actually laid out.
pub(crate) fn monospace_row_height(ui: &egui::Ui) -> f32 {
    ui.text_style_height(&egui::TextStyle::Monospace) + 3.0
}

/// Convert a `Vec<RenderSpan>` into a single egui `LayoutJob`.
///
/// All spans share a monospace font; control-byte badges get a coloured
/// background and reduced size (9 pt).  Because every glyph lives in one
/// widget there are no inter-widget gaps regardless of `item_spacing`.
pub(crate) fn spans_to_layout_job(spans: &[RenderSpan], ctx: &egui::Context) -> LayoutJob {
    spans_to_layout_job_with_badge_context(
        spans,
        BadgeRenderContext {
            view: ViewSettings {
                show_non_printable: true,
                ..ViewSettings::default()
            },
            is_focused_line: true,
        },
        ctx,
    )
}

pub(crate) fn spans_to_layout_job_with_badge_context(
    spans: &[RenderSpan],
    badge_ctx: BadgeRenderContext,
    ctx: &egui::Context,
) -> LayoutJob {
    let styler = ContextualTokenStyler::new(badge_ctx, ctx.global_style().visuals.dark_mode);
    if !badge_ctx.view.show_non_printable {
        let filtered: Vec<RenderSpan> = spans
            .iter()
            .filter(|s| !matches!(s, RenderSpan::Replacement(text, _) if styler.is_hex_badge(text)))
            .cloned()
            .collect();
        return spans_to_layout_job_with_styler(&filtered, &styler, ctx);
    }
    spans_to_layout_job_with_styler(spans, &styler, ctx)
}

pub(crate) fn spans_to_layout_job_with_styler(
    spans: &[RenderSpan],
    styler: &dyn TokenStyler,
    ctx: &egui::Context,
) -> LayoutJob {
    let style = ctx.global_style();
    let mono_id = egui::TextStyle::Monospace.resolve(&style);
    let palette = theme::Palette::of(style.visuals.dark_mode);
    let default_color = palette.ink;

    let mut job = LayoutJob::default();

    for span in spans {
        match span {
            RenderSpan::Normal(text) => {
                job.append(
                    text,
                    0.0,
                    TextFormat {
                        font_id: mono_id.clone(),
                        color: default_color,
                        ..Default::default()
                    },
                );
            }
            RenderSpan::Replacement(text, color) if styler.is_hex_badge(text) => {
                let badge = text.strip_prefix("\\x").unwrap_or(text);
                job.append(badge, 2.0, styler.style_hex_badge(badge, color));
            }
            RenderSpan::Replacement(text, color) => {
                job.append(
                    text,
                    2.0,
                    TextFormat {
                        font_id: mono_id.clone(),
                        color: marker_color(color, palette),
                        ..Default::default()
                    },
                );
            }
            RenderSpan::NewlineSymbol(text) => {
                job.append(
                    text,
                    0.0,
                    TextFormat {
                        font_id: mono_id.clone(),
                        color: palette.ink_dim,
                        ..Default::default()
                    },
                );
            }
            RenderSpan::Truncated { shown, total } => {
                job.append(
                    &format!(" [… +{} chars]", total - shown),
                    0.0,
                    TextFormat {
                        font_id: mono_id.clone(),
                        color: palette.ink_dim,
                        ..Default::default()
                    },
                );
            }
        }
    }

    job
}

fn span_color32(c: &Color) -> egui::Color32 {
    egui::Color32::from_rgba_premultiplied(c.r, c.g, c.b, c.a)
}

/// Colour of a marker glyph drawn in place of a character. The renderer picks
/// the meaning (red for NUL, orange for an undecodable byte, the rest are
/// whitespace markers); the theme picks a shade readable on its own ground.
fn marker_color(c: &Color, palette: &theme::Palette) -> egui::Color32 {
    if *c == Color::RED {
        palette.error
    } else if *c == Color::ORANGE {
        palette.warn
    } else {
        palette.ink_dim
    }
}

trait ThemeStrategy {
    fn badge_bg(&self, base: egui::Color32, palette: BadgePalette) -> egui::Color32;
    fn badge_fg(&self) -> egui::Color32;
}

struct DarkThemeStrategy;
struct LightThemeStrategy;

struct ContextualTokenStyler {
    badge_ctx: BadgeRenderContext,
    dark_mode: bool,
}

impl ContextualTokenStyler {
    fn new(badge_ctx: BadgeRenderContext, dark_mode: bool) -> Self {
        Self {
            badge_ctx,
            dark_mode,
        }
    }

    fn theme(&self) -> &'static dyn ThemeStrategy {
        if self.dark_mode {
            &DarkThemeStrategy
        } else {
            &LightThemeStrategy
        }
    }
}

impl TokenStyler for ContextualTokenStyler {
    fn style_hex_badge(&self, _hex: &str, color: &Color) -> TextFormat {
        let theme = self.theme();
        let badge_bg = theme.badge_bg(span_color32(color), self.badge_ctx.view.badge_palette);
        let show_bg = match self.badge_ctx.view.badge_density {
            BadgeDensity::AlwaysVisible => true,
            BadgeDensity::FocusedLineEmphasis => self.badge_ctx.is_focused_line,
            BadgeDensity::Minimal => false,
        };
        TextFormat {
            font_id: egui::FontId::monospace(9.0),
            color: theme.badge_fg(),
            background: if show_bg {
                badge_bg
            } else {
                egui::Color32::TRANSPARENT
            },
            ..Default::default()
        }
    }
}

impl ThemeStrategy for DarkThemeStrategy {
    fn badge_bg(&self, base: egui::Color32, palette: BadgePalette) -> egui::Color32 {
        match palette {
            BadgePalette::Adaptive => base,
            BadgePalette::Warm => egui::Color32::from_rgb(255, 174, 96),
            BadgePalette::Cool => egui::Color32::from_rgb(140, 180, 255),
        }
    }
    fn badge_fg(&self) -> egui::Color32 {
        egui::Color32::from_rgb(20, 20, 20)
    }
}
impl ThemeStrategy for LightThemeStrategy {
    fn badge_bg(&self, base: egui::Color32, palette: BadgePalette) -> egui::Color32 {
        match palette {
            BadgePalette::Adaptive => base,
            BadgePalette::Warm => egui::Color32::from_rgb(250, 202, 140),
            BadgePalette::Cool => egui::Color32::from_rgb(166, 201, 255),
        }
    }
    fn badge_fg(&self) -> egui::Color32 {
        egui::Color32::from_rgb(25, 25, 25)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct BadgeRenderContext {
    pub view: ViewSettings,
    pub is_focused_line: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HighlightRange {
    pub start: usize,
    pub end: usize,
}

/// Adapter from `presentation::VisualToken` (semantic layer) to the
/// renderer's `HighlightSpec` (paint layer).
///
/// The match is exhaustive on `TokenKind` so that adding a new variant
/// to the presentation enum forces an update here — a new visual
/// semantic cannot silently fall through to a "no highlight" arm.
///
/// `is_current_match_line` toggles the foreground (orange) vs
/// background (yellow) treatment for `SearchMatch` tokens; that
/// per-line decision is owned by the caller because it depends on the
/// navigation cursor, not on the token itself.
pub(crate) fn tokens_to_highlight_specs(
    tokens: &[presentation::VisualToken],
    is_current_match_line: bool,
) -> Vec<HighlightSpec> {
    use presentation::TokenKind;
    tokens
        .iter()
        .filter_map(|tok| {
            let layer = match tok.token_kind {
                TokenKind::Text => return None,
                TokenKind::SearchMatch if is_current_match_line => {
                    HighlightLayer::CurrentSearchMatch
                }
                TokenKind::SearchMatch => HighlightLayer::OtherSearchMatch,
                TokenKind::HiddenChar => HighlightLayer::HiddenBytes,
                TokenKind::PatternMatch(slot) => HighlightLayer::Pattern(slot),
            };
            Some(HighlightSpec {
                range: HighlightRange {
                    start: tok.span.start,
                    end: tok.span.end,
                },
                layer,
            })
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HighlightLayer {
    CurrentSearchMatch,
    OtherSearchMatch,
    HiddenBytes,
    /// A standing highlight pattern, by palette slot (R-8).
    Pattern(u8),
}

pub(crate) use desk_ui::theme::HIGHLIGHT_PALETTE;

pub(crate) const HIGHLIGHT_PALETTE_NAMES: [&str; 8] = [
    "Yellow", "Green", "Blue", "Pink", "Orange", "Violet", "Teal", "Grey",
];

pub(crate) fn highlight_slot_color(slot: u8, palette: &theme::Palette) -> egui::Color32 {
    palette.pattern_fill(HIGHLIGHT_PALETTE[(slot as usize) % HIGHLIGHT_PALETTE.len()])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HighlightSpec {
    pub range: HighlightRange,
    pub layer: HighlightLayer,
}

impl From<(usize, usize)> for HighlightRange {
    fn from((start, end): (usize, usize)) -> Self {
        Self { start, end }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HighlightLayerPriority {
    SpecialTokenOverHighlight,
}

pub(crate) fn spans_to_layout_job_layered(
    content: &str,
    specs: &[HighlightSpec],
    config: &RenderConfig,
    badge_ctx: BadgeRenderContext,
    ctx: &egui::Context,
) -> LayoutJob {
    if specs.is_empty() {
        return spans_to_layout_job_with_badge_context(
            &render_line(content, config),
            badge_ctx,
            ctx,
        );
    }

    let clen = content.len();
    let mut boundaries = vec![0usize, clen];
    for spec in specs {
        // Snap to char boundaries: a spec landing mid-char must widen to
        // the nearest boundary instead of producing a segment that
        // `content.get()` rejects — dropping segments makes line text
        // silently disappear (P0-1).
        boundaries.push(snap_to_char_boundary(content, spec.range.start));
        boundaries.push(snap_to_char_boundary(content, spec.range.end));
    }
    boundaries.sort_unstable();
    boundaries.dedup();

    let mut segments: Vec<(usize, usize, Option<HighlightLayer>)> = Vec::new();
    for pair in boundaries.windows(2) {
        let seg_start = pair[0];
        let seg_end = pair[1];
        if seg_start >= seg_end {
            continue;
        }
        let layer = resolve_segment_layer(seg_start, seg_end, specs, clen);
        segments.push((seg_start, seg_end, layer));
    }

    let mut job = LayoutJob::default();
    let n = segments.len();
    for (seg_idx, (seg_start, seg_end, layer)) in segments.into_iter().enumerate() {
        let seg = match content.get(seg_start..seg_end) {
            Some(s) => s,
            None => continue,
        };
        // Suppress the newline symbol on non-final segments to avoid duplicate markers.
        let seg_config = if seg_idx + 1 < n && config.show_newline_symbols {
            let mut c = config.clone();
            c.show_newline_symbols = false;
            c
        } else {
            config.clone()
        };
        let spans = render_line(seg, &seg_config);
        let palette = theme::Palette::current(ctx);
        let (bg, fg) = match layer {
            // Solid, with its own text colour: the hit you are on has to win
            // against every other colour on the screen.
            Some(HighlightLayer::CurrentSearchMatch) => (palette.hit, palette.on_hit),
            Some(HighlightLayer::OtherSearchMatch) => (palette.hit_fill(), palette.ink),
            Some(HighlightLayer::HiddenBytes) => (palette.hidden_byte_fill(), palette.ink),
            Some(HighlightLayer::Pattern(slot)) => {
                (highlight_slot_color(slot, palette), palette.ink)
            }
            None => (egui::Color32::TRANSPARENT, palette.ink),
        };
        append_spans_with_bg(
            &mut job,
            &spans,
            bg,
            fg,
            HighlightLayerPriority::SpecialTokenOverHighlight,
            badge_ctx,
            ctx,
        );
    }
    job
}

/// Clamp `idx` into `content` and walk back to the nearest char boundary.
fn snap_to_char_boundary(content: &str, mut idx: usize) -> usize {
    idx = idx.min(content.len());
    while idx > 0 && !content.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn resolve_segment_layer(
    seg_start: usize,
    seg_end: usize,
    specs: &[HighlightSpec],
    clen: usize,
) -> Option<HighlightLayer> {
    let mut layer = None;
    for spec in specs {
        let s = spec.range.start.min(clen);
        let e = spec.range.end.min(clen);
        if s < seg_end && seg_start < e {
            layer = Some(match (layer, spec.layer) {
                (Some(HighlightLayer::CurrentSearchMatch), _) => HighlightLayer::CurrentSearchMatch,
                (_, HighlightLayer::CurrentSearchMatch) => HighlightLayer::CurrentSearchMatch,
                (_, HighlightLayer::OtherSearchMatch) => HighlightLayer::OtherSearchMatch,
                (current, HighlightLayer::HiddenBytes) => {
                    current.unwrap_or(HighlightLayer::HiddenBytes)
                }
                // A search hit outranks a standing pattern; between two
                // patterns the first one declared wins, so the colours
                // don't flicker with match order.
                (Some(current), HighlightLayer::Pattern(_)) => current,
                (None, HighlightLayer::Pattern(slot)) => HighlightLayer::Pattern(slot),
            });
        }
    }
    layer
}

#[expect(clippy::too_many_lines, clippy::too_many_arguments, reason = "legacy")]
fn append_spans_with_bg(
    job: &mut LayoutJob,
    spans: &[RenderSpan],
    bg: egui::Color32,
    fg: egui::Color32,
    priority: HighlightLayerPriority,
    badge_ctx: BadgeRenderContext,
    ctx: &egui::Context,
) {
    let style = ctx.global_style();
    let mono_id = egui::TextStyle::Monospace.resolve(&style);
    let palette = theme::Palette::of(style.visuals.dark_mode);

    for span in spans {
        match span {
            RenderSpan::Normal(text) => {
                job.append(
                    text,
                    0.0,
                    TextFormat {
                        font_id: mono_id.clone(),
                        color: fg,
                        background: bg,
                        ..Default::default()
                    },
                );
            }
            RenderSpan::Replacement(text, color) if DefaultTokenStyler.is_hex_badge(text) => {
                // Badge background may override highlight for readability according to policy.
                let badge = text.strip_prefix("\\x").unwrap_or(text);
                if !badge_ctx.view.show_non_printable {
                    continue;
                }
                let badge_bg = match priority {
                    HighlightLayerPriority::SpecialTokenOverHighlight => {
                        let strategy: &dyn ThemeStrategy = if ctx.global_style().visuals.dark_mode {
                            &DarkThemeStrategy
                        } else {
                            &LightThemeStrategy
                        };
                        strategy.badge_bg(span_color32(color), badge_ctx.view.badge_palette)
                    }
                };
                let badge_fg = if ctx.global_style().visuals.dark_mode {
                    DarkThemeStrategy.badge_fg()
                } else {
                    LightThemeStrategy.badge_fg()
                };
                let show_bg = match badge_ctx.view.badge_density {
                    BadgeDensity::AlwaysVisible => true,
                    BadgeDensity::FocusedLineEmphasis => badge_ctx.is_focused_line,
                    BadgeDensity::Minimal => false,
                };
                job.append(
                    badge,
                    2.0,
                    TextFormat {
                        font_id: egui::FontId::monospace(9.0),
                        color: badge_fg,
                        background: if show_bg {
                            badge_bg
                        } else {
                            egui::Color32::TRANSPARENT
                        },
                        ..Default::default()
                    },
                );
            }
            RenderSpan::Replacement(text, color) => {
                job.append(
                    text,
                    2.0,
                    TextFormat {
                        font_id: mono_id.clone(),
                        color: marker_color(color, palette),
                        background: bg,
                        ..Default::default()
                    },
                );
            }
            RenderSpan::NewlineSymbol(text) => {
                job.append(
                    text,
                    0.0,
                    TextFormat {
                        font_id: mono_id.clone(),
                        color: palette.ink_dim,
                        background: egui::Color32::TRANSPARENT,
                        ..Default::default()
                    },
                );
            }
            RenderSpan::Truncated { shown, total } => {
                job.append(
                    &format!(" [… +{} chars]", total - shown),
                    0.0,
                    TextFormat {
                        font_id: mono_id.clone(),
                        color: palette.ink_dim,
                        ..Default::default()
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use presentation::{TokenKind, VisualSpan, VisualToken};

    fn token(start: usize, end: usize, kind: TokenKind) -> VisualToken {
        VisualToken::new(VisualSpan { start, end }, kind)
    }

    #[test]
    fn text_tokens_produce_no_highlight_specs() {
        let tokens = [token(0, 5, TokenKind::Text)];
        assert!(tokens_to_highlight_specs(&tokens, false).is_empty());
        assert!(tokens_to_highlight_specs(&tokens, true).is_empty());
    }

    #[test]
    fn search_match_layer_depends_on_current_match_flag() {
        let tokens = [token(2, 5, TokenKind::SearchMatch)];
        let other = tokens_to_highlight_specs(&tokens, false);
        let current = tokens_to_highlight_specs(&tokens, true);
        assert_eq!(other.len(), 1);
        assert_eq!(current.len(), 1);
        assert_eq!(other[0].layer, HighlightLayer::OtherSearchMatch);
        assert_eq!(current[0].layer, HighlightLayer::CurrentSearchMatch);
        assert_eq!(other[0].range.start, 2);
        assert_eq!(other[0].range.end, 5);
    }

    #[test]
    fn hidden_char_kind_routes_to_hidden_bytes_layer() {
        let tokens = [token(0, 4, TokenKind::HiddenChar)];
        let specs = tokens_to_highlight_specs(&tokens, false);
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].layer, HighlightLayer::HiddenBytes);
    }
}
