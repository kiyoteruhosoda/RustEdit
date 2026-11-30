//! Presentation-layer types and strategies.
//!
//! Boundary contract:
//!
//! * **Generation (this module).** Pure, theme-independent token
//!   generation. Takes raw text + a `HighlightRuleSet` and returns
//!   `VisualToken`s. Knows nothing about egui colours or fonts.
//! * **Look transformation (`crate::ui::TokenStyler` and friends).** Maps
//!   `VisualToken`s and `RenderSpan`s to egui `TextFormat` based on the
//!   active theme. Lives in `ui::mod`.
//!
//! Design notes (DDD / SOLID):
//!
//! * Single Responsibility — each type has one reason to change. Strategies
//!   translate text → tokens, rules emit tokens for their concern, presenters
//!   compose them. Theme / font concerns live entirely in `ui::mod`.
//! * Open/Closed — adding a new highlight semantic means dropping in a new
//!   `HighlightRule` impl. The `LogLinePresenter` does not need to change.
//! * Liskov — `ProjectionStrategy` is a single-method abstraction; any impl
//!   can be substituted.
//! * Interface Segregation — `HighlightRule` and `ProjectionStrategy` are
//!   one-method traits. Consumers depend only on what they call.
//! * Dependency Inversion — presenters and view code depend on
//!   `Arc<dyn ProjectionStrategy>` / `Arc<HighlightRuleSet>`, not on the
//!   concrete `DefaultLogProjection` / rule types.
//!
//! `TokenKind` is the single enum that drives every token-aware decision.
//! Match arms over it must stay exhaustive — adding a new variant (DSL
//! preview highlight, schema-aware column, …) becomes a compile error in
//! every consumer that has not been updated.

use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisualSpan {
    pub start: usize,
    pub end: usize,
}

/// Kinds of token that the presentation layer can emit.
///
/// `#[non_exhaustive]` is intentionally NOT applied: we want every
/// downstream `match` to break the build when a new variant is added.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    Text,
    SearchMatch,
    HiddenChar,
    /// A user-defined highlight pattern matched here (R-8). The payload is
    /// the palette slot, so several patterns can be on screen at once and
    /// keep their own colour.
    PatternMatch(u8),
}

impl TokenKind {
    /// Layer used by default when a rule does not pick one explicitly.
    /// Centralised so a new variant only needs one arm here, and any
    /// rule that builds tokens by `TokenKind` alone stays consistent.
    pub fn default_layer(self) -> StyleLayer {
        match self {
            TokenKind::Text => StyleLayer::Base,
            TokenKind::PatternMatch(_) => StyleLayer::Pattern,
            TokenKind::SearchMatch => StyleLayer::Search,
            TokenKind::HiddenChar => StyleLayer::HiddenChar,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum StyleLayer {
    Base = 0,
    /// Below `Search`: the hit you just searched for must stay the most
    /// visible thing on the line even where a standing highlight overlaps.
    Pattern = 5,
    Search = 10,
    HiddenChar = 20,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisualToken {
    pub span: VisualSpan,
    pub token_kind: TokenKind,
    pub style_layer: StyleLayer,
}

impl VisualToken {
    pub fn new(span: VisualSpan, token_kind: TokenKind) -> Self {
        let style_layer = token_kind.default_layer();
        Self {
            span,
            token_kind,
            style_layer,
        }
    }
}

// ── Highlight rules ──────────────────────────────────────────────────────────

pub trait HighlightRule: Send + Sync {
    fn apply(&self, text: &str) -> Vec<VisualToken>;
}

/// Highlight pre-computed byte ranges as `SearchMatch` tokens.
///
/// Used for the search-engine output where match positions are already
/// known per line — there is no need to re-scan the text. Out-of-range
/// bounds are silently clipped so the rule never panics on stale ranges.
pub struct PrecomputedSearchMatchRule {
    pub ranges: Vec<VisualSpan>,
}

impl PrecomputedSearchMatchRule {
    pub fn new(ranges: impl IntoIterator<Item = (usize, usize)>) -> Self {
        Self {
            ranges: ranges
                .into_iter()
                .map(|(start, end)| VisualSpan { start, end })
                .collect(),
        }
    }
}

impl HighlightRule for PrecomputedSearchMatchRule {
    fn apply(&self, text: &str) -> Vec<VisualToken> {
        let max = text.len();
        self.ranges
            .iter()
            .filter_map(|span| {
                let start = span.start.min(max);
                let end = span.end.min(max);
                if start >= end {
                    return None;
                }
                Some(VisualToken::new(
                    VisualSpan { start, end },
                    TokenKind::SearchMatch,
                ))
            })
            .collect()
    }
}

/// Emit a `HiddenChar` token for every `\xNN` escape sequence the
/// byte-renderer leaves in the projected text. Drives the "this slice
/// of the line is a non-printable byte" background highlight, so the
/// user can spot binary data inside otherwise textual lines without
/// reading badge glyphs.
pub struct HiddenBytesRule;

impl HighlightRule for HiddenBytesRule {
    fn apply(&self, text: &str) -> Vec<VisualToken> {
        let bytes = text.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i + 4 <= bytes.len() {
            if bytes[i] == b'\\'
                && bytes[i + 1] == b'x'
                && bytes[i + 2].is_ascii_hexdigit()
                && bytes[i + 3].is_ascii_hexdigit()
            {
                out.push(VisualToken::new(
                    VisualSpan {
                        start: i,
                        end: i + 4,
                    },
                    TokenKind::HiddenChar,
                ));
                i += 4;
            } else {
                i += 1;
            }
        }
        out
    }
}

/// Colour every match of the user's standing highlight patterns (R-8).
///
/// Patterns arrive pre-compiled (once per frame, not once per line) paired
/// with their palette slot, so a hundred visible lines cost a hundred scans
/// rather than a hundred regex compilations.
pub struct PatternHighlightRule {
    patterns: Arc<Vec<(u8, rust_log_view::domain::filter_pipeline::CompiledFilter)>>,
}

impl PatternHighlightRule {
    pub fn new(
        patterns: Arc<Vec<(u8, rust_log_view::domain::filter_pipeline::CompiledFilter)>>,
    ) -> Self {
        Self { patterns }
    }
}

impl HighlightRule for PatternHighlightRule {
    fn apply(&self, text: &str) -> Vec<VisualToken> {
        let mut out = Vec::new();
        for (color, compiled) in self.patterns.iter() {
            for (start, end) in compiled.find_match_ranges(text) {
                if start >= end {
                    continue;
                }
                out.push(VisualToken::new(
                    VisualSpan { start, end },
                    TokenKind::PatternMatch(*color),
                ));
            }
        }
        out
    }
}

/// Ordered set of highlight rules that produce overlapping `VisualToken`s.
///
/// A rule set is constructor-injected into projection strategies and
/// presenters so that different screens can carry their own pipeline
/// without any global state — the canonical Dependency Inversion shape.
#[derive(Default)]
pub struct HighlightRuleSet {
    rules: Vec<Box<dyn HighlightRule>>,
}

impl HighlightRuleSet {
    pub fn new(rules: Vec<Box<dyn HighlightRule>>) -> Self {
        Self { rules }
    }

    pub fn layered_tokens(&self, text: &str) -> Vec<VisualToken> {
        let mut out: Vec<VisualToken> = self.rules.iter().flat_map(|r| r.apply(text)).collect();
        out.sort_by(|a, b| {
            a.style_layer
                .cmp(&b.style_layer)
                .then(a.span.start.cmp(&b.span.start))
                .then(a.span.end.cmp(&b.span.end))
        });
        out
    }
}

// ── Projection strategies ────────────────────────────────────────────────────

/// Translates raw text into `VisualToken`s, given a `HighlightRuleSet`.
///
/// Single-method trait by design (Interface Segregation). Concrete
/// implementations may add per-screen behaviour (e.g. always emit a
/// base `Text` token covering the line, fold whitespace, etc.).
pub trait ProjectionStrategy: Send + Sync {
    fn build_tokens(&self, text: &str, highlights: &HighlightRuleSet) -> Vec<VisualToken>;
}

/// Default projection used by the line-oriented Log / Search Results
/// views. Emits a base `Text` token for the full line plus whatever the
/// rule set produces. The `Text` token guarantees full byte coverage so
/// downstream layout code can rely on it.
#[derive(Default)]
pub struct DefaultLogProjection;

impl ProjectionStrategy for DefaultLogProjection {
    fn build_tokens(&self, text: &str, highlights: &HighlightRuleSet) -> Vec<VisualToken> {
        if text.is_empty() {
            return Vec::new();
        }
        let mut tokens = vec![VisualToken::new(
            VisualSpan {
                start: 0,
                end: text.len(),
            },
            TokenKind::Text,
        )];
        tokens.extend(highlights.layered_tokens(text));
        tokens
    }
}

// ── Presenter ────────────────────────────────────────────────────────────────

/// Composes a projection strategy with a highlight rule set.
///
/// The presenter is intentionally a thin orchestration object: SRP keeps
/// rendering / theming out of here, and Dependency Inversion lets the
/// caller swap projection or rule set per screen.
pub struct LogLinePresenter {
    strategy: Arc<dyn ProjectionStrategy>,
    highlights: Arc<HighlightRuleSet>,
}

impl LogLinePresenter {
    pub fn new(strategy: Arc<dyn ProjectionStrategy>, highlights: Arc<HighlightRuleSet>) -> Self {
        Self {
            strategy,
            highlights,
        }
    }

    pub fn present_tokens(&self, raw: &str) -> Vec<VisualToken> {
        self.strategy.build_tokens(raw, &self.highlights)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct WordRule(&'static str, TokenKind);
    impl HighlightRule for WordRule {
        fn apply(&self, text: &str) -> Vec<VisualToken> {
            text.match_indices(self.0)
                .map(|(start, m)| {
                    VisualToken::new(
                        VisualSpan {
                            start,
                            end: start + m.len(),
                        },
                        self.1,
                    )
                })
                .collect()
        }
    }

    #[test]
    fn token_kind_default_layer_is_exhaustive() {
        for kind in [
            TokenKind::Text,
            TokenKind::SearchMatch,
            TokenKind::HiddenChar,
        ] {
            let layer = kind.default_layer();
            assert!(matches!(
                layer,
                StyleLayer::Base | StyleLayer::Search | StyleLayer::HiddenChar
            ));
        }
    }

    #[test]
    fn default_log_projection_emits_base_then_highlights() {
        let rules = HighlightRuleSet::new(vec![Box::new(WordRule("foo", TokenKind::SearchMatch))]);
        let strategy = DefaultLogProjection;
        let tokens = strategy.build_tokens("xx foo yy foo", &rules);
        assert_eq!(tokens[0].token_kind, TokenKind::Text);
        let matches: Vec<_> = tokens
            .iter()
            .filter(|t| t.token_kind == TokenKind::SearchMatch)
            .collect();
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].style_layer, StyleLayer::Search);
    }

    #[test]
    fn presenter_uses_injected_rules() {
        let rules = Arc::new(HighlightRuleSet::new(vec![Box::new(WordRule(
            "abc",
            TokenKind::SearchMatch,
        ))]));
        let presenter = LogLinePresenter::new(Arc::new(DefaultLogProjection), rules);
        let tokens = presenter.present_tokens("abc def abc");
        let n = tokens
            .iter()
            .filter(|t| t.token_kind == TokenKind::SearchMatch)
            .count();
        assert_eq!(n, 2);
    }

    #[test]
    fn precomputed_rule_clips_out_of_range_spans() {
        let rule = PrecomputedSearchMatchRule::new([(0, 3), (10, 100), (200, 300)]);
        let tokens = rule.apply("hello");
        // (0,3) clips fine, (10,100) collapses to (5,5) → dropped,
        // (200,300) collapses to (5,5) → dropped.
        assert_eq!(tokens.len(), 1);
        assert_eq!(tokens[0].span.start, 0);
        assert_eq!(tokens[0].span.end, 3);
    }

    #[test]
    fn hidden_bytes_rule_emits_token_per_escape() {
        let rule = HiddenBytesRule;
        let tokens = rule.apply(r"hello\x00world\x1B!");
        assert_eq!(tokens.len(), 2);
        assert!(tokens.iter().all(|t| t.token_kind == TokenKind::HiddenChar));
        assert_eq!(tokens[0].span.start, 5);
        assert_eq!(tokens[0].span.end, 9);
        assert_eq!(tokens[1].span.start, 14);
        assert_eq!(tokens[1].span.end, 18);
    }

    #[test]
    fn hidden_bytes_rule_ignores_non_hex_payload() {
        let rule = HiddenBytesRule;
        // `\xZZ` is not a hex escape — should not produce a token.
        let tokens = rule.apply(r"plain\xZZtext");
        assert!(tokens.is_empty());
    }
}
