/// A color used for special-character highlighting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const RED: Color = Color::rgba(220, 50, 50, 255);
    pub const ORANGE: Color = Color::rgba(220, 130, 30, 255);
    pub const BLUE: Color = Color::rgba(60, 120, 220, 255);
    pub const PURPLE: Color = Color::rgba(150, 60, 200, 255);
    pub const GRAY: Color = Color::rgba(150, 150, 150, 200);
}

/// A single piece of a rendered line, carrying display text and optional color.
///
/// The entire line is represented as `Vec<RenderSpan>` — the UI iterates over
/// these and draws each span with its associated color.
#[derive(Debug, Clone, PartialEq)]
pub enum RenderSpan {
    /// Regular printable text — displayed in the default foreground color.
    Normal(String),
    /// A special/replaced character (NUL, control char, invalid byte, whitespace symbol)
    /// displayed in the given color.
    Replacement(String, Color),
    /// Newline symbol shown at the end of the line (e.g. `↵` or `␍↵`).
    NewlineSymbol(String),
    /// Indicates that the line was truncated: `shown` chars were displayed, `total` is full length.
    Truncated { shown: usize, total: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonPrintableTokenKind {
    Nul,
    AsciiControl,
    ReplacementChar,
    Tab,
    FullWidthSpace,
    Nbsp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NonPrintableToken {
    pub kind: NonPrintableTokenKind,
    pub raw: String,
    pub display: String,
    pub byte_span: (usize, usize),
}

impl RenderSpan {
    /// The display text of this span.
    pub fn text(&self) -> &str {
        match self {
            Self::Normal(s) | Self::Replacement(s, _) | Self::NewlineSymbol(s) => s,
            Self::Truncated { .. } => "[truncated]",
        }
    }

    /// The color to use, or `None` for the default foreground.
    pub fn color(&self) -> Option<Color> {
        match self {
            Self::Replacement(_, c) => Some(*c),
            Self::NewlineSymbol(_) => Some(Color::GRAY),
            _ => None,
        }
    }
}

/// Configuration that controls which special characters are made visible.
#[derive(Debug, Clone)]
pub struct RenderConfig {
    /// Show newline markers (`↵` / `␍↵`) at line ends.
    pub show_newline_symbols: bool,
    /// Show full-width space (U+3000 / U+00A0) as `␣`, TAB as `→`.
    pub show_whitespace: bool,
    /// Show ASCII control characters as `\xXX`.
    pub show_control_chars: bool,
    /// Lines longer than this many chars are truncated.  0 = no limit.
    pub max_line_chars: usize,
}

impl RenderConfig {
    /// Compact fingerprint of every field that changes rendered output.
    /// Used as a cache-revision component so caches rebuild lines when a
    /// visualization toggle flips (N-16).
    ///
    /// Exhaustively destructures `self` on purpose: adding a field to
    /// `RenderConfig` then becomes a compile error HERE, instead of a new
    /// option silently missing from cache invalidation.
    pub fn signature(&self) -> u64 {
        let Self {
            show_newline_symbols,
            show_whitespace,
            show_control_chars,
            max_line_chars,
        } = self;
        let mut bits = 0u64;
        bits |= *show_newline_symbols as u64;
        bits |= (*show_whitespace as u64) << 1;
        bits |= (*show_control_chars as u64) << 2;
        bits | ((*max_line_chars as u64) << 3)
    }
}

impl Default for RenderConfig {
    fn default() -> Self {
        Self {
            show_newline_symbols: true,
            show_whitespace: true,
            show_control_chars: true,
            max_line_chars: 10_000,
        }
    }
}
