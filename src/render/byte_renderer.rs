use crate::render::render_span::{
    Color, NonPrintableToken, NonPrintableTokenKind, RenderConfig, RenderSpan,
};

/// Converts a decoded line string into a sequence of `RenderSpan`s.
///
/// All special characters (NUL markers, control chars, full-width spaces, newlines)
/// are handled uniformly through a single pass — no special-casing at call sites.
pub trait ByteRenderer: Send + Sync {
    fn render(&self, s: &str, config: &RenderConfig) -> Vec<RenderSpan>;
}

/// The default renderer. Processes every character through a single unified pass.
pub struct DefaultRenderer;

impl ByteRenderer for DefaultRenderer {
    fn render(&self, s: &str, config: &RenderConfig) -> Vec<RenderSpan> {
        render_line(s, config)
    }
}

/// Core rendering logic — a single unified pass over every character.
pub fn render_line(s: &str, config: &RenderConfig) -> Vec<RenderSpan> {
    // Detect trailing newline type before we process chars
    let (body, newline_marker) = split_newline(s);

    let total_chars = body.chars().count();
    let limit = if config.max_line_chars == 0 {
        usize::MAX
    } else {
        config.max_line_chars
    };

    let mut spans: Vec<RenderSpan> = Vec::new();
    let mut normal_buf = String::new();
    let mut shown = 0usize;
    let mut truncated = false;

    let chars: Vec<char> = body.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if let Some((token, consumed)) = classify_escaped_control_token(&chars[i..], config) {
            if shown + consumed > limit {
                truncated = true;
                break;
            }
            shown += consumed;
            flush_normal(&mut normal_buf, &mut spans);
            spans.push(token);
            i += consumed;
            continue;
        }

        let ch = chars[i];
        if shown >= limit {
            truncated = true;
            break;
        }
        shown += 1;

        let span_opt = classify_char(ch, config);
        match span_opt {
            Some(span) => {
                flush_normal(&mut normal_buf, &mut spans);
                spans.push(span);
            }
            None => {
                normal_buf.push(ch);
            }
        }
        i += 1;
    }

    flush_normal(&mut normal_buf, &mut spans);

    if truncated {
        spans.push(RenderSpan::Truncated {
            shown: limit,
            total: total_chars,
        });
    }

    // Append newline symbol after content (even after truncation)
    if config.show_newline_symbols
        && let Some(sym) = newline_marker
    {
        spans.push(RenderSpan::NewlineSymbol(sym.to_string()));
    }

    spans
}

/// Byte-position mapping from a decoded source line to its visualized form.
///
/// `render_line` rewrites the source (TAB→`→`, control bytes→`\xNN`,
/// trailing newline→`↵`), so byte offsets computed against the *decoded*
/// string — e.g. `SearchMatch::match_spans` from the search engine — do not
/// line up with the *visual* string the LogView lays out. Applying them
/// unmapped shifts highlights and, worse, can land on non-char boundaries
/// where the renderer silently drops whole segments (P0-1).
///
/// Build the map with the same `RenderConfig` used for `render_line` and
/// translate every span through [`VisualPositionMap::map_span`] before
/// handing it to the highlight pipeline. Spans that start inside a replaced
/// character are widened to cover the whole replacement; spans past the
/// truncation point or inside the trailing newline clamp to the end of the
/// visual body (the newline symbol / truncation marker are never
/// highlighted).
#[derive(Debug, Clone)]
pub struct VisualPositionMap {
    /// Contiguous segments covering the consumed source body, ascending.
    segments: Vec<MapSegment>,
    /// Source bytes consumed before truncation / trailing newline.
    source_body_len: usize,
    /// Visual bytes emitted for the body (excludes newline symbol and
    /// truncation marker).
    visual_body_len: usize,
}

#[derive(Debug, Clone, Copy)]
struct MapSegment {
    src_start: usize,
    src_len: usize,
    vis_start: usize,
    vis_len: usize,
    /// Source bytes appear verbatim in the visual string (1:1 offsets).
    identity: bool,
}

impl VisualPositionMap {
    /// Walks `s` exactly like `render_line` does (same escape handling,
    /// same truncation rule) and records source→visual byte segments.
    pub fn build(s: &str, config: &RenderConfig) -> Self {
        let (body, _marker) = split_newline(s);
        let limit = if config.max_line_chars == 0 {
            usize::MAX
        } else {
            config.max_line_chars
        };

        let chars: Vec<char> = body.chars().collect();
        let mut segments: Vec<MapSegment> = Vec::new();
        let mut src_pos = 0usize;
        let mut vis_pos = 0usize;
        let mut shown = 0usize;
        let mut i = 0usize;

        while i < chars.len() {
            if let Some((token, consumed)) = classify_escaped_control_token(&chars[i..], config) {
                if shown + consumed > limit {
                    break;
                }
                shown += consumed;
                let src_len: usize = chars[i..i + consumed].iter().map(|c| c.len_utf8()).sum();
                let vis_len = token.text().len();
                segments.push(MapSegment {
                    src_start: src_pos,
                    src_len,
                    vis_start: vis_pos,
                    vis_len,
                    identity: false,
                });
                src_pos += src_len;
                vis_pos += vis_len;
                i += consumed;
                continue;
            }

            let ch = chars[i];
            if shown >= limit {
                break;
            }
            shown += 1;

            match classify_char(ch, config) {
                Some(span) => {
                    let vis_len = span.text().len();
                    segments.push(MapSegment {
                        src_start: src_pos,
                        src_len: ch.len_utf8(),
                        vis_start: vis_pos,
                        vis_len,
                        identity: false,
                    });
                    src_pos += ch.len_utf8();
                    vis_pos += vis_len;
                }
                None => {
                    let len = ch.len_utf8();
                    match segments.last_mut() {
                        Some(seg) if seg.identity && seg.src_start + seg.src_len == src_pos => {
                            seg.src_len += len;
                            seg.vis_len += len;
                        }
                        _ => segments.push(MapSegment {
                            src_start: src_pos,
                            src_len: len,
                            vis_start: vis_pos,
                            vis_len: len,
                            identity: true,
                        }),
                    }
                    src_pos += len;
                    vis_pos += len;
                }
            }
            i += 1;
        }

        Self {
            segments,
            source_body_len: src_pos,
            visual_body_len: vis_pos,
        }
    }

    /// Segment containing source byte `p`, if any.
    fn segment_at(&self, p: usize) -> Option<&MapSegment> {
        let idx = self
            .segments
            .partition_point(|seg| seg.src_start + seg.src_len <= p);
        self.segments.get(idx).filter(|seg| seg.src_start <= p)
    }

    /// Map an inclusive start position: positions inside a replacement
    /// round *down* so the whole replacement is covered.
    fn map_start(&self, p: usize) -> usize {
        if p >= self.source_body_len {
            return self.visual_body_len;
        }
        match self.segment_at(p) {
            Some(seg) if seg.identity => seg.vis_start + (p - seg.src_start),
            Some(seg) => seg.vis_start,
            None => self.visual_body_len,
        }
    }

    /// Map an exclusive end position: positions inside a replacement round
    /// *up* so the whole replacement stays covered.
    fn map_end(&self, p: usize) -> usize {
        if p >= self.source_body_len {
            return self.visual_body_len;
        }
        match self.segment_at(p) {
            Some(seg) if p == seg.src_start => seg.vis_start,
            Some(seg) if seg.identity => seg.vis_start + (p - seg.src_start),
            Some(seg) => seg.vis_start + seg.vis_len,
            None => self.visual_body_len,
        }
    }

    /// Translate a `(start, end)` byte span from source to visual
    /// coordinates. Returns `None` when the span maps to nothing visible
    /// (fully truncated or empty).
    pub fn map_span(&self, span: (usize, usize)) -> Option<(usize, usize)> {
        let (s, e) = span;
        if e <= s {
            return None;
        }
        let vs = self.map_start(s);
        let ve = self.map_end(e);
        (vs < ve).then_some((vs, ve))
    }
}

pub fn detect_non_printable_tokens(s: &str, config: &RenderConfig) -> Vec<NonPrintableToken> {
    let mut out = Vec::new();
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if let Some((kind, display)) = classify_escaped_control_marker(&chars, i, config) {
            let start = chars[i].0;
            let end = if i + 4 < chars.len() {
                chars[i + 4].0
            } else {
                s.len()
            };
            out.push(NonPrintableToken {
                kind,
                raw: s[start..end].to_string(),
                display,
                byte_span: (start, end),
            });
            i += 4;
            continue;
        }
        let (byte_idx, ch) = chars[i];
        let span = (byte_idx, byte_idx + ch.len_utf8());
        match ch {
            '\x00' => out.push(NonPrintableToken {
                kind: NonPrintableTokenKind::Nul,
                raw: "\\x00".into(),
                display: "\\x00".into(),
                byte_span: span,
            }),
            '\u{FFFD}' => out.push(NonPrintableToken {
                kind: NonPrintableTokenKind::ReplacementChar,
                raw: ch.to_string(),
                display: "\\u{FFFD}".into(),
                byte_span: span,
            }),
            '\t' if config.show_whitespace => out.push(NonPrintableToken {
                kind: NonPrintableTokenKind::Tab,
                raw: "\\t".into(),
                display: "→".into(),
                byte_span: span,
            }),
            '\u{3000}' if config.show_whitespace => out.push(NonPrintableToken {
                kind: NonPrintableTokenKind::FullWidthSpace,
                raw: ch.to_string(),
                display: "␣".into(),
                byte_span: span,
            }),
            '\u{00A0}' if config.show_whitespace => out.push(NonPrintableToken {
                kind: NonPrintableTokenKind::Nbsp,
                raw: ch.to_string(),
                display: "⍽".into(),
                byte_span: span,
            }),
            _ if config.show_control_chars && ch.is_ascii_control() && ch != '\n' && ch != '\r' => {
                out.push(NonPrintableToken {
                    kind: NonPrintableTokenKind::AsciiControl,
                    raw: ch.to_string(),
                    display: format!("\\x{:02X}", ch as u8),
                    byte_span: span,
                })
            }
            _ => {}
        }
        i += 1;
    }
    out
}

fn classify_escaped_control_marker(
    chars: &[(usize, char)],
    i: usize,
    config: &RenderConfig,
) -> Option<(NonPrintableTokenKind, String)> {
    if !config.show_control_chars || i + 3 >= chars.len() {
        return None;
    }
    if chars[i].1 != '\\' || chars[i + 1].1 != 'x' {
        return None;
    }
    let hi = chars[i + 2].1;
    let lo = chars[i + 3].1;
    if !(hi.is_ascii_hexdigit() && lo.is_ascii_hexdigit()) {
        return None;
    }
    let code = u8::from_str_radix(&format!("{hi}{lo}"), 16).ok()?;
    if !is_ascii_control_code(code) {
        return None;
    }
    let kind = if code == 0x00 {
        NonPrintableTokenKind::Nul
    } else {
        NonPrintableTokenKind::AsciiControl
    };
    Some((kind, format!("\\x{code:02X}")))
}

fn classify_escaped_control_token(
    chars: &[char],
    config: &RenderConfig,
) -> Option<(RenderSpan, usize)> {
    if !config.show_control_chars || chars.len() < 4 {
        return None;
    }
    if chars[0] != '\\' || chars[1] != 'x' {
        return None;
    }
    let hi = chars[2];
    let lo = chars[3];
    if !(hi.is_ascii_hexdigit() && lo.is_ascii_hexdigit()) {
        return None;
    }
    let code = u8::from_str_radix(&format!("{hi}{lo}"), 16).ok()?;
    if !is_ascii_control_code(code) {
        return None;
    }
    let text = format!("\\x{:02X}", code);
    Some((RenderSpan::Replacement(text, Color::ORANGE), 4))
}

fn is_ascii_control_code(code: u8) -> bool {
    (0x00..=0x1F).contains(&code) || code == 0x7F
}

/// Classify a single character into a special `RenderSpan`, or `None` for normal text.
fn classify_char(ch: char, config: &RenderConfig) -> Option<RenderSpan> {
    match ch {
        // NUL marker (already replaced by decode_bytes as the literal string "\\x00")
        // This branch handles U+0000 if it ever slips through
        '\x00' => Some(RenderSpan::Replacement("\\x00".to_string(), Color::RED)),

        // TAB
        '\t' if config.show_whitespace => {
            Some(RenderSpan::Replacement("→".to_string(), Color::BLUE))
        }

        // Full-width space U+3000
        '\u{3000}' if config.show_whitespace => {
            Some(RenderSpan::Replacement("␣".to_string(), Color::PURPLE))
        }

        // Non-breaking space U+00A0
        '\u{00A0}' if config.show_whitespace => {
            Some(RenderSpan::Replacement("⍽".to_string(), Color::PURPLE))
        }

        // Unicode replacement character U+FFFD
        '\u{FFFD}' => Some(RenderSpan::Replacement(
            "\\u{FFFD}".to_string(),
            Color::ORANGE,
        )),

        // NUL-marker strings introduced by decode_bytes are already plain text "\\x00"
        // We handle them as Normal because they are printable ASCII

        // ASCII control characters C0 (except TAB which is handled above)
        ch if config.show_control_chars && ch.is_ascii_control() && ch != '\n' && ch != '\r' => {
            let code = ch as u8;
            Some(RenderSpan::Replacement(
                format!("\\x{code:02X}"),
                Color::ORANGE,
            ))
        }

        // Newlines should have been stripped by split_newline — treat as normal if they
        // somehow remain (avoids double newline markers)
        '\n' | '\r' => None,

        _ => None,
    }
}

/// Split a decoded line string into (body, optional_newline_marker).
///
/// Returns the body without trailing newline bytes, and a symbol for the newline type.
fn split_newline(s: &str) -> (&str, Option<&'static str>) {
    if let Some(body) = s.strip_suffix("\r\n") {
        (body, Some("␍↵"))
    } else if let Some(body) = s.strip_suffix('\n') {
        (body, Some("↵"))
    } else if let Some(body) = s.strip_suffix('\r') {
        (body, Some("␍"))
    } else {
        (s, None)
    }
}

/// Flush accumulated normal text into `spans` and clear the buffer.
fn flush_normal(buf: &mut String, spans: &mut Vec<RenderSpan>) {
    if !buf.is_empty() {
        spans.push(RenderSpan::Normal(std::mem::take(buf)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::render_span::{Color, RenderConfig, RenderSpan};

    fn cfg() -> RenderConfig {
        RenderConfig::default()
    }

    fn spans_text(spans: &[RenderSpan]) -> String {
        spans.iter().map(|s| s.text()).collect()
    }

    fn find_replacement(spans: &[RenderSpan], text: &str) -> Option<Color> {
        for span in spans {
            if let RenderSpan::Replacement(t, c) = span
                && t == text
            {
                return Some(*c);
            }
        }
        None
    }

    #[test]
    fn normal_text_passthrough() {
        let spans = render_line("hello world", &cfg());
        assert_eq!(spans_text(&spans), "hello world");
        assert!(spans.iter().all(|s| matches!(s, RenderSpan::Normal(_))));
    }

    #[test]
    fn nul_byte_becomes_red_replacement() {
        // decode_bytes replaces \x00 with literal "\\x00", but raw NUL may appear
        let spans = render_line("ok\x00data", &cfg());
        let color = find_replacement(&spans, "\\x00");
        assert_eq!(color, Some(Color::RED), "NUL must be red replacement");
    }

    #[test]
    fn lf_newline_symbol_appended() {
        let spans = render_line("line\n", &cfg());
        let has_nl = spans
            .iter()
            .any(|s| matches!(s, RenderSpan::NewlineSymbol(t) if t == "↵"));
        assert!(has_nl, "LF newline symbol missing, got: {spans:?}");
    }

    #[test]
    fn crlf_newline_symbol_appended() {
        let spans = render_line("line\r\n", &cfg());
        let has_crlf = spans
            .iter()
            .any(|s| matches!(s, RenderSpan::NewlineSymbol(t) if t == "␍↵"));
        assert!(has_crlf, "CRLF symbol missing, got: {spans:?}");
    }

    #[test]
    fn cr_only_newline_symbol() {
        let spans = render_line("line\r", &cfg());
        let has_cr = spans
            .iter()
            .any(|s| matches!(s, RenderSpan::NewlineSymbol(t) if t == "␍"));
        assert!(has_cr, "CR-only symbol missing");
    }

    #[test]
    fn tab_becomes_blue_arrow() {
        let spans = render_line("col1\tcol2", &cfg());
        let color = find_replacement(&spans, "→");
        assert_eq!(color, Some(Color::BLUE), "TAB must be blue →");
    }

    #[test]
    fn fullwidth_space_becomes_purple_symbol() {
        let line = "normal\u{3000}text";
        let spans = render_line(line, &cfg());
        let color = find_replacement(&spans, "␣");
        assert_eq!(
            color,
            Some(Color::PURPLE),
            "Full-width space must be purple ␣"
        );
    }

    #[test]
    fn replacement_char_fffd_becomes_orange() {
        let spans = render_line("bad\u{FFFD}byte", &cfg());
        let color = find_replacement(&spans, "\\u{FFFD}");
        assert_eq!(color, Some(Color::ORANGE));
    }

    #[test]
    fn control_char_becomes_orange_hex() {
        // ESC = 0x1B
        let spans = render_line("esc\x1Bseq", &cfg());
        let color = find_replacement(&spans, "\\x1B");
        assert_eq!(
            color,
            Some(Color::ORANGE),
            "control char must be orange \\xXX"
        );
    }

    #[test]
    fn detect_non_printable_tokens_counts_escaped_nul_marker() {
        let tokens = detect_non_printable_tokens("prefix\\x00suffix", &cfg());
        assert_eq!(tokens.len(), 1);
        assert_eq!(tokens[0].kind, NonPrintableTokenKind::Nul);
        assert_eq!(tokens[0].display, "\\x00");
    }

    #[test]
    fn detect_non_printable_tokens_counts_escaped_control_marker() {
        let tokens = detect_non_printable_tokens("A\\x1FB", &cfg());
        assert_eq!(tokens.len(), 1);
        assert_eq!(tokens[0].kind, NonPrintableTokenKind::AsciiControl);
        assert_eq!(tokens[0].display, "\\x1F");
    }

    #[test]
    fn escaped_printable_hex_is_not_control_badge() {
        let spans = render_line(r"prefix\x41suffix", &cfg());
        assert!(
            spans
                .iter()
                .all(|s| !matches!(s, RenderSpan::Replacement(t, _) if t == "\\x41")),
            "printable escaped byte must stay normal text"
        );
    }

    #[test]
    fn newline_symbols_disabled() {
        let mut c = cfg();
        c.show_newline_symbols = false;
        let spans = render_line("line\n", &c);
        assert!(
            spans
                .iter()
                .all(|s| !matches!(s, RenderSpan::NewlineSymbol(_))),
            "newline symbols should be suppressed"
        );
    }

    #[test]
    fn whitespace_visibility_disabled() {
        let mut c = cfg();
        c.show_whitespace = false;
        let spans = render_line("col\tcol2", &c);
        // TAB should pass through as Normal when whitespace visibility is off
        assert!(
            spans
                .iter()
                .all(|s| !matches!(s, RenderSpan::Replacement(t, _) if t == "→")),
            "TAB should not be replaced when show_whitespace=false"
        );
    }

    #[test]
    fn long_line_truncated() {
        let mut c = cfg();
        c.max_line_chars = 10;
        let long = "a".repeat(20);
        let spans = render_line(&long, &c);
        let truncated = spans.iter().any(|s| {
            matches!(
                s,
                RenderSpan::Truncated {
                    shown: 10,
                    total: 20
                }
            )
        });
        assert!(truncated, "long line must be truncated, got: {spans:?}");
    }

    #[test]
    fn truncated_span_has_correct_counts() {
        let mut c = cfg();
        c.max_line_chars = 5;
        let spans = render_line("0123456789", &c);
        if let Some(RenderSpan::Truncated { shown, total }) = spans
            .iter()
            .find(|s| matches!(s, RenderSpan::Truncated { .. }))
        {
            assert_eq!(*shown, 5);
            assert_eq!(*total, 10);
        } else {
            panic!("no Truncated span found");
        }
    }

    #[test]
    fn no_limit_processes_all() {
        let mut c = cfg();
        c.max_line_chars = 0; // disabled
        let long = "x".repeat(50_000);
        let spans = render_line(&long, &c);
        assert!(
            spans
                .iter()
                .all(|s| !matches!(s, RenderSpan::Truncated { .. }))
        );
    }

    #[test]
    fn truncation_count_uses_source_char_units_for_escaped_controls() {
        let mut c = cfg();
        c.max_line_chars = 4;
        let spans = render_line(r"\x00Z", &c);
        assert!(
            spans
                .iter()
                .any(|s| matches!(s, RenderSpan::Truncated { shown: 4, total: 5 })),
            "truncation metadata must be consistent when escaped controls are consumed"
        );
    }
}
