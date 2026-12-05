//! Visualization of control characters (layer 4; spec §9.8 / E-8).
//!
//! Drawing **with line segments and rectangles** rather than glyphs removes the font
//! dependency. The symbol kind is emitted as a [`ControlSymbol`]; the renderer draws
//! the actual shape.
//!
//! | Target | Symbol | Columns |
//! |---|---|---|
//! | TAB | Stretchable right arrow | Tab width |
//! | Half-width space | Middle dot | 1 |
//! | Full-width space | Dashed box + middle dot | 2 |
//! | LF | `↓` | 1 column at end of line |
//! | CR | `←` | 1 column at end of line |
//! | CRLF | `↵` | 1 column at end of line |
//! | VT/FF/NEL/LS/PS | Dashed box | 1 column at end of line |
//! | EOF | `[EOF]` | 1 column at end of the last line |
//!
//! Line-break symbols and EOF are placed **at the end of the last wrapped row of the
//! logical line**. They are not added at the end of rows in the middle of a wrap (no
//! line break exists there).

use std::ops::Range;

use edicore_layout::{Column, LayoutRow, LayoutSnapshot, LineBreak, LogicalLine};

use super::VersionedState;
use crate::decoration::{Decoration, DecorationSource};
use crate::geometry::Rgba;
use crate::style::{ControlSymbol, SpanShape, TextStyle};

/// Display options (spec §9.8).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[expect(clippy::struct_excessive_bools, reason = "legacy")]
pub struct ControlCharOptions {
    pub show_tab: bool,
    pub show_full_space: bool,
    /// Middle dot for half-width spaces (hidden by default)
    pub show_half_space: bool,
    /// Line-break symbols (distinguishing CR / LF / CRLF)
    pub show_line_break: bool,
    /// `[EOF]` at the end of the file
    pub show_eof: bool,
}

impl Default for ControlCharOptions {
    fn default() -> Self {
        ControlCharOptions {
            show_tab: true,
            show_full_space: true,
            show_half_space: false,
            show_line_break: true,
            show_eof: true,
        }
    }
}

/// Line-break kind and EOF information per logical line (E-8).
///
/// Since the draw thread does not reference `Document` (P2), line-break kinds are
/// pushed here beforehand. `line_breaks[i]` is the line break that terminates logical
/// line i (`None` for the last line).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineBreakInfo {
    breaks: Vec<Option<LineBreak>>,
}

impl LineBreakInfo {
    #[must_use]
    pub fn new(breaks: Vec<Option<LineBreak>>) -> LineBreakInfo {
        LineBreakInfo { breaks }
    }

    fn get(&self, line: LogicalLine) -> Option<LineBreak> {
        self.breaks.get(line.0 as usize).copied().flatten()
    }

    fn is_last_line(&self, line: LogicalLine) -> bool {
        !self.breaks.is_empty() && line.0 as usize + 1 == self.breaks.len()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct State {
    options: ControlCharOptions,
    breaks: LineBreakInfo,
}

/// Control-character visualization.
pub struct ControlCharSource {
    state: VersionedState<State>,
    color: Rgba,
}

impl ControlCharSource {
    #[must_use]
    pub fn new(color: Rgba, options: ControlCharOptions) -> ControlCharSource {
        ControlCharSource {
            state: VersionedState::new(State {
                options,
                breaks: LineBreakInfo::default(),
            }),
            color,
        }
    }

    pub fn set_options(&self, options: ControlCharOptions) {
        self.state.update(|s| {
            if s.options == options {
                return false;
            }
            s.options = options;
            true
        });
    }

    /// Replaces the line-break kind of each logical line (spec §4.3 / E-8).
    ///
    /// Pass the results of `Document::line_break` for every logical line, in order.
    pub fn set_line_breaks(&self, breaks: LineBreakInfo) {
        self.state.update(|s| {
            if s.breaks == breaks {
                return false;
            }
            s.breaks = breaks;
            true
        });
    }
}

/// Line-break kind → symbol.
fn symbol_of(br: LineBreak) -> ControlSymbol {
    match br {
        LineBreak::Lf => ControlSymbol::LineFeed,
        LineBreak::Cr => ControlSymbol::CarriageReturn,
        LineBreak::Crlf => ControlSymbol::CrLf,
        LineBreak::Vt | LineBreak::Ff | LineBreak::Nel | LineBreak::Ls | LineBreak::Ps => {
            ControlSymbol::OtherBreak
        }
    }
}

impl DecorationSource for ControlCharSource {
    fn layer(&self) -> u8 {
        crate::decoration::layer::UNDERLAY
    }

    fn collect(&self, snap: &LayoutSnapshot, rows: Range<LayoutRow>, out: &mut Vec<Decoration>) {
        let Some(state) = self.state.get() else {
            return;
        };
        let options = state.options;
        let style = TextStyle {
            fg: Some(self.color),
            ..TextStyle::default()
        };
        let mut push = |row: LayoutRow, cols: Range<Column>, symbol: ControlSymbol| {
            out.push(Decoration::shaped_span(
                row,
                cols,
                style,
                SpanShape::Symbol(symbol),
            ));
        };

        for row_no in rows.start.0..rows.end.0 {
            let Some(row) = snap.row(LayoutRow(row_no)) else {
                continue;
            };
            let layout_row = LayoutRow(row_no);

            // Symbols for the characters within the row
            for (b, ch) in row.text.char_indices() {
                let symbol = match ch {
                    '\t' if options.show_tab => ControlSymbol::Tab,
                    ' ' if options.show_half_space => ControlSymbol::HalfSpace,
                    '\u{3000}' if options.show_full_space => ControlSymbol::FullSpace,
                    _ => continue,
                };
                // Derive the width from the layout (col_of_byte) instead of defining it
                // twice alongside the width table
                let c0 = row.col_at(b);
                let c1 = row.col_at(b + ch.len_utf8());
                push(layout_row, c0..Column(c1.0.max(c0.0)), symbol);
            }

            // Line break / EOF goes only at the end of the logical line's last wrapped row
            let is_last_wrap_row = snap
                .line(row.source)
                .is_some_and(|l| usize::from(row.wrap_index) + 1 == l.rows().len());
            if !is_last_wrap_row {
                continue;
            }
            let end = Column(row.width_cols);
            let after = Column(row.width_cols + 1);
            if options.show_line_break {
                if let Some(br) = state.breaks.get(row.source) {
                    push(layout_row, end..after, symbol_of(br));
                    continue;
                }
            }
            if options.show_eof && state.breaks.is_last_line(row.source) {
                push(layout_row, end..after, ControlSymbol::Eof);
            }
        }
    }

    fn version(&self) -> u64 {
        self.state.version()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use edicore_layout::{Document, FontMetrics, LayoutConfig, LayoutEngine, WrapMode};

    fn setup(text: &str, wrap: WrapMode) -> (std::sync::Arc<LayoutSnapshot>, LineBreakInfo) {
        let doc = Document::from_text(text);
        let config = LayoutConfig {
            wrap,
            ..LayoutConfig::default()
        };
        let snap = LayoutEngine::new(config, FontMetrics::headless()).rebuild_all(&doc);
        let breaks = LineBreakInfo::new(
            (0..doc.line_count())
                .map(|i| doc.line_break(LogicalLine(i)))
                .collect(),
        );
        (snap, breaks)
    }

    fn symbols(out: &[Decoration]) -> Vec<ControlSymbol> {
        out.iter()
            .filter_map(|d| match d {
                Decoration::Span {
                    shape: SpanShape::Symbol(s),
                    ..
                } => Some(*s),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn distinguishes_cr_lf_and_crlf() {
        let (snap, breaks) = setup("a\r\nb\nc\rd", WrapMode::NoWrap);
        let src = ControlCharSource::new(Rgba::rgb(1, 2, 3), ControlCharOptions::default());
        src.set_line_breaks(breaks);
        let mut out = Vec::new();
        src.collect(&snap, LayoutRow(0)..LayoutRow(snap.row_count()), &mut out);
        assert_eq!(
            symbols(&out),
            vec![
                ControlSymbol::CrLf,
                ControlSymbol::LineFeed,
                ControlSymbol::CarriageReturn,
                ControlSymbol::Eof,
            ]
        );
    }

    #[test]
    fn unicode_breaks_use_other_symbol() {
        let (snap, breaks) = setup("a\u{2028}b", WrapMode::NoWrap);
        let src = ControlCharSource::new(Rgba::rgb(1, 2, 3), ControlCharOptions::default());
        src.set_line_breaks(breaks);
        let mut out = Vec::new();
        src.collect(&snap, LayoutRow(0)..LayoutRow(snap.row_count()), &mut out);
        assert_eq!(
            symbols(&out),
            vec![ControlSymbol::OtherBreak, ControlSymbol::Eof]
        );
    }

    #[test]
    fn tab_and_spaces_are_marked() {
        let (snap, breaks) = setup("a\tb　c d", WrapMode::NoWrap);
        let src = ControlCharSource::new(
            Rgba::rgb(1, 2, 3),
            ControlCharOptions {
                show_half_space: true,
                show_line_break: false,
                show_eof: false,
                ..ControlCharOptions::default()
            },
        );
        src.set_line_breaks(breaks);
        let mut out = Vec::new();
        src.collect(&snap, LayoutRow(0)..LayoutRow(snap.row_count()), &mut out);
        assert_eq!(
            symbols(&out),
            vec![
                ControlSymbol::Tab,
                ControlSymbol::FullSpace,
                ControlSymbol::HalfSpace,
            ]
        );
        // TAB's column width matches the layout's tab stop (a = 1 column → tab is 3 columns)
        let Decoration::Span { cols, .. } = &out[0] else {
            panic!("Span");
        };
        assert_eq!(cols.clone(), Column(1)..Column(4));
    }

    /// No line-break symbol at the end of a row in the middle of a wrap.
    #[test]
    fn line_break_symbol_only_on_last_wrap_row() {
        let (snap, breaks) = setup("aaaaaaaaaaaa\nb", WrapMode::FixedColumn(4));
        let src = ControlCharSource::new(Rgba::rgb(1, 2, 3), ControlCharOptions::default());
        src.set_line_breaks(breaks);
        let mut out = Vec::new();
        src.collect(&snap, LayoutRow(0)..LayoutRow(snap.row_count()), &mut out);
        assert!(snap.row_count() > 2, "assumes the line wraps");
        assert_eq!(
            symbols(&out),
            vec![ControlSymbol::LineFeed, ControlSymbol::Eof]
        );
    }

    #[test]
    fn options_disable_symbols() {
        let (snap, breaks) = setup("a\tb\n", WrapMode::NoWrap);
        let src = ControlCharSource::new(
            Rgba::rgb(1, 2, 3),
            ControlCharOptions {
                show_tab: false,
                show_full_space: false,
                show_half_space: false,
                show_line_break: false,
                show_eof: false,
            },
        );
        src.set_line_breaks(breaks);
        let mut out = Vec::new();
        src.collect(&snap, LayoutRow(0)..LayoutRow(snap.row_count()), &mut out);
        assert!(out.is_empty());
    }
}
