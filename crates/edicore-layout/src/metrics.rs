//! Font metrics (spec §5.4).

/// Font measurements that underlie the integer grid.
///
/// All integers (P3). Computed only when the font is loaded and when the DPI changes, and
/// **never recomputed** at any other time. `char_width` is the advance of `'0'` (U+0030)
/// rounded to the nearest integer (the computation is the backend's job = edicore-d2d).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FontMetrics {
    /// Integer. ascent + descent + line_gap, rounded up
    pub line_height: i32,
    /// Fixed pitch based on half-width characters. Integer
    pub char_width: i32,
    /// From the top of the line to the baseline. Integer
    pub baseline: i32,
    pub dpi: u32,
}

impl FontMetrics {
    /// Default values for tests / headless use (96dpi / 8x16 grid).
    #[must_use]
    pub fn headless() -> FontMetrics {
        FontMetrics {
            line_height: 16,
            char_width: 8,
            baseline: 13,
            dpi: 96,
        }
    }
}
