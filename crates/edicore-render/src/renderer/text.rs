//! Painting the text area: rows, runs, decorations, underlay and overlay.

use super::*;

impl Renderer {
    /// TextArea: composited in the fixed layer order 0..=5 (spec §6.2).
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    pub(super) fn paint_text_area(
        &self,
        snap: &LayoutSnapshot,
        vp: &Viewport,
        rows: &Range<LayoutRow>,
        bounds: PixelRect,
        scratch: &mut Scratch,
        target: &mut dyn RenderTarget,
    ) {
        let area = clip(vp.text_area_rect(), bounds);
        if area.is_empty() {
            return;
        }
        target.push_clip(area);

        // Layer 0: Background (built into the engine)
        target.fill_rect(area, self.theme.background);

        // Layer 1: LineBackground (whole-line background; full TextArea width)
        for dec in &self.buckets[usize::from(layer::LINE_BACKGROUND)] {
            if let Decoration::Line { row, style } = dec {
                if let Some(bg) = style.bg {
                    target.fill_rect(self.row_rect(vp, *row, &area), bg);
                }
            }
        }

        // Layer 2: Selection / search-hit background (column-range rectangles)
        for dec in &self.buckets[usize::from(layer::SELECTION)] {
            if let Decoration::Span {
                row, cols, style, ..
            } = dec
            {
                if let Some(bg) = style.bg {
                    target.fill_rect(self.span_rect(vp, *row, cols.clone()), bg);
                }
            }
        }

        // Layer 3: Text (body glyphs; this is the only layer that draws glyphs)
        let text_bucket = &self.buckets[usize::from(layer::TEXT)];
        for row_no in rows.start.0..rows.end.0 {
            if let Some(row) = snap.row(LayoutRow(row_no)) {
                // From the bucket sorted by ascending row, cut out only this row's entries
                let lo = text_bucket.partition_point(|d| d.row().0 < row_no);
                let hi = text_bucket.partition_point(|d| d.row().0 <= row_no);
                self.paint_text_row(
                    snap,
                    vp,
                    LayoutRow(row_no),
                    &row,
                    &text_bucket[lo..hi],
                    scratch,
                    target,
                );
            }
        }

        // Layer 4: Underlay (underlines, wavy lines, column guides, control-character
        // symbols; rectangles and lines only)
        for dec in &self.buckets[usize::from(layer::UNDERLAY)] {
            self.paint_underlay(vp, dec, target);
        }

        // Layer 5: Overlay (caret, IME, matching brackets)
        for dec in &self.buckets[usize::from(layer::OVERLAY)] {
            self.paint_overlay(vp, dec, target);
        }

        target.pop_clip();
    }

    /// Body glyphs of one display row (spec §6.2 layer 3).
    ///
    /// Switches the foreground style by layer-3 `Span` decorations (syntax highlighting
    /// etc.) and splits runs at tabs. Advances are only integer column × `char_width` (P3).
    #[expect(clippy::too_many_lines, clippy::too_many_arguments, reason = "legacy")]
    pub(super) fn paint_text_row(
        &self,
        snap: &LayoutSnapshot,
        vp: &Viewport,
        row_no: LayoutRow,
        row: &RowRef<'_>,
        spans: &[Decoration],
        scratch: &mut Scratch,
        target: &mut dyn RenderTarget,
    ) {
        if row.text.is_empty() {
            return;
        }
        let base = TextStyle {
            fg: Some(self.theme.text),
            ..TextStyle::default()
        };

        // Collect the column break points (reusing scratch)
        scratch.cuts.clear();
        scratch.cuts.push(0);
        scratch.cuts.push(row.width_cols);
        for dec in spans {
            if let Decoration::Span { cols, .. } = dec {
                scratch.cuts.push(cols.start.0.min(row.width_cols));
                scratch.cuts.push(cols.end.0.min(row.width_cols));
            }
        }
        scratch.cuts.sort_unstable();
        scratch.cuts.dedup();

        let config = snap.config();
        let cuts = std::mem::take(&mut scratch.cuts);
        for w in cuts.windows(2) {
            let (c0, c1) = (w[0], w[1]);
            if c0 >= c1 {
                continue;
            }
            // The last span covering this segment wins (later wins)
            let style = spans
                .iter()
                .rev()
                .find_map(|d| match d {
                    Decoration::Span { cols, style, .. }
                        if cols.start.0 <= c0 && cols.end.0 >= c1 =>
                    {
                        Some(style)
                    }
                    _ => None,
                })
                .map_or(base, |s| {
                    let mut merged = *s;
                    if merged.fg.is_none() {
                        merged.fg = base.fg;
                    }
                    merged
                });

            let b0 = row.byte_of_col(Column(c0));
            let b1 = row.byte_of_col(Column(c1));
            if b0 >= b1 {
                continue;
            }
            // Split the run at tabs (tabs have no glyph)
            let seg = &row.text[b0..b1];
            let mut run_start = b0;
            for (i, ch) in seg.char_indices() {
                if ch == '\t' {
                    let abs = b0 + i;
                    self.emit_run(
                        vp,
                        row_no,
                        row,
                        run_start,
                        abs,
                        &style,
                        config.ambiguous,
                        scratch,
                        target,
                    );
                    run_start = abs + 1;
                }
            }
            self.emit_run(
                vp,
                row_no,
                row,
                run_start,
                b1,
                &style,
                config.ambiguous,
                scratch,
                target,
            );
        }
        scratch.cuts = cuts;

        if row.truncated {
            self.paint_truncation_marker(vp, row_no, row, scratch, target);
        }
    }

    /// Truncation marker (E-21).
    ///
    /// A line such as a 10 MB single line has its layout itself truncated at the first
    /// 1 MiB, so the screen no longer shows that "there is more". A symbol is drawn at the
    /// end of the row to make the truncation point visible. `Document` holds the full
    /// text, so search, the DSL and export are not affected by this marker.
    #[expect(clippy::too_many_arguments, reason = "legacy")]
    pub(super) fn paint_truncation_marker(
        &self,
        vp: &Viewport,
        row_no: LayoutRow,
        row: &RowRef<'_>,
        scratch: &mut Scratch,
        target: &mut dyn RenderTarget,
    ) {
        let cw = vp.metrics.char_width;
        let origin = vp.to_pixel(LayoutPos {
            row: row_no,
            col: Column(row.width_cols),
        });
        let style = TextStyle {
            fg: Some(self.theme.truncation_marker),
            ..TextStyle::default()
        };
        scratch.advances.clear();
        scratch
            .advances
            .extend(TRUNCATION_MARKER.chars().map(|_| cw));
        let run = GlyphRun {
            text: TRUNCATION_MARKER,
            advances: &scratch.advances,
        };
        target.draw_run(origin, &run, &style);
    }

    #[expect(clippy::too_many_arguments, reason = "legacy")]
    pub(super) fn emit_run(
        &self,
        vp: &Viewport,
        row_no: LayoutRow,
        row: &RowRef<'_>,
        b0: usize,
        b1: usize,
        style: &TextStyle,
        ambiguous: edicore_layout::AmbiguousWidth,
        scratch: &mut Scratch,
        target: &mut dyn RenderTarget,
    ) {
        if b0 >= b1 {
            return;
        }
        let text = &row.text[b0..b1];
        if text.is_empty() {
            return;
        }
        let cw = vp.metrics.char_width;
        scratch.advances.clear();
        scratch.advances.extend(
            text.chars()
                .map(|ch| i32::try_from(char_columns(ch, ambiguous)).unwrap_or(0) * cw),
        );
        let origin = vp.to_pixel(LayoutPos {
            row: row_no,
            col: row.col_at(b0),
        });
        let run = GlyphRun {
            text,
            advances: &scratch.advances,
        };
        target.draw_run(origin, &run, style);
        // Underline/strikethrough (when included in a layer-3 Span decoration)
        if style.decoration != TextDecoration::None {
            let width: i32 = scratch.advances.iter().sum();
            self.draw_decoration_line(vp, origin, width, style, target);
        }
    }

    #[expect(clippy::too_many_arguments, reason = "legacy")]
    pub(super) fn draw_decoration_line(
        &self,
        vp: &Viewport,
        origin: PixelPos,
        width: i32,
        style: &TextStyle,
        target: &mut dyn RenderTarget,
    ) {
        let color = style.fg.unwrap_or(self.theme.text);
        let lh = vp.metrics.line_height;
        let (y, kind) = match style.decoration {
            TextDecoration::Underline => (origin.y + lh - 1, LineKind::Solid),
            TextDecoration::Wave => (origin.y + lh - 1, LineKind::Wave),
            TextDecoration::Strike => (origin.y + lh / 2, LineKind::Solid),
            TextDecoration::DottedUnderline => (origin.y + lh - 1, LineKind::Dash),
            TextDecoration::DoubleUnderline => {
                // Double underline (the IME focused clause of spec §8.2)
                for dy in [lh - 1, lh - 3] {
                    target.draw_line(
                        PixelPos {
                            x: origin.x,
                            y: origin.y + dy,
                        },
                        PixelPos {
                            x: origin.x + width,
                            y: origin.y + dy,
                        },
                        color,
                        LineKind::Solid,
                    );
                }
                return;
            }
            TextDecoration::None => return,
        };
        target.draw_line(
            PixelPos { x: origin.x, y },
            PixelPos {
                x: origin.x + width,
                y,
            },
            color,
            kind,
        );
    }

    /// Layer 4: drawn with rectangles and lines only (spec §6.2 / §9.8).
    ///
    /// `SpanShape` states how to draw (E-19). The renderer does no geometric guessing.
    pub(super) fn paint_underlay(
        &self,
        vp: &Viewport,
        dec: &Decoration,
        target: &mut dyn RenderTarget,
    ) {
        match dec {
            Decoration::Span {
                row,
                cols,
                style,
                shape,
            } => {
                let color = style.fg.unwrap_or(self.theme.text);
                match shape {
                    SpanShape::VerticalRule => {
                        let p = vp.to_pixel(LayoutPos {
                            row: *row,
                            col: cols.start,
                        });
                        target.draw_line(
                            p,
                            PixelPos {
                                x: p.x,
                                y: p.y + vp.metrics.line_height,
                            },
                            color,
                            LineKind::Solid,
                        );
                    }
                    SpanShape::DashedOutline => {
                        let rect = self.span_rect(vp, *row, cols.clone());
                        target.draw_rect(rect, style.bg.unwrap_or(color), 1);
                    }
                    SpanShape::Symbol(symbol) => {
                        let rect = self.span_rect(vp, *row, cols.clone());
                        paint_control_symbol(rect, *symbol, color, vp, target);
                    }
                    SpanShape::Fill => {
                        if style.decoration != TextDecoration::None {
                            let origin = vp.to_pixel(LayoutPos {
                                row: *row,
                                col: cols.start,
                            });
                            let width = i32::try_from(cols.end.0.saturating_sub(cols.start.0))
                                .unwrap_or(0)
                                * vp.metrics.char_width;
                            self.draw_decoration_line(vp, origin, width, style, target);
                        } else if let Some(bg) = style.bg {
                            target.fill_rect(self.span_rect(vp, *row, cols.clone()), bg);
                        }
                    }
                }
            }
            Decoration::Line { row, style } => {
                if let Some((color, kind)) = style.underline {
                    // 1px above the bottom of the row, full TextArea width (spec §9.5)
                    let area = vp.text_area_rect();
                    let rect = self.row_rect(vp, *row, &area);
                    let y = rect.y + vp.metrics.line_height - 1;
                    target.draw_line(
                        PixelPos { x: area.x, y },
                        PixelPos { x: area.right(), y },
                        color,
                        kind,
                    );
                }
            }
            // Single-point decorations emitted by layer-4 sources (such as the IME
            // composition caret). Dropping them would draw no marker at all, so they are
            // handled the same way.
            Decoration::Overlay { .. } => self.paint_overlay(vp, dec, target),
        }
    }

    /// Layer 5: caret, IME, matching brackets (spec §6.2 / §9.4).
    pub(super) fn paint_overlay(
        &self,
        vp: &Viewport,
        dec: &Decoration,
        target: &mut dyn RenderTarget,
    ) {
        let Decoration::Overlay { row, col, kind } = dec else {
            return;
        };
        let p = vp.to_pixel(LayoutPos {
            row: *row,
            col: *col,
        });
        let lh = vp.metrics.line_height;
        let cw = vp.metrics.char_width;
        match kind {
            crate::style::OverlayKind::Caret { primary, overwrite } => {
                let color = if *primary {
                    self.theme.caret
                } else {
                    self.theme.caret_secondary
                };
                if *overwrite {
                    // Overwrite mode: rectangle of the 1 column below (translucent
                    // inversion is done in compositing)
                    target.fill_rect(
                        PixelRect::new(p.x, p.y, cw, lh),
                        Rgba::new(color.r, color.g, color.b, 128),
                    );
                } else {
                    // Insert mode: 2px-wide vertical line (DPI scaling is done by the backend)
                    target.fill_rect(PixelRect::new(p.x, p.y, 2, lh), color);
                }
            }
            crate::style::OverlayKind::ImeComposition { .. } => {
                let y = p.y + lh - 1;
                target.draw_line(
                    PixelPos { x: p.x, y },
                    PixelPos { x: p.x + cw, y },
                    self.theme.ime_underline,
                    LineKind::Solid,
                );
            }
            crate::style::OverlayKind::MatchingBracket => {
                target.draw_rect(
                    PixelRect::new(p.x, p.y, cw, lh),
                    self.theme.bracket_match,
                    1,
                );
            }
            crate::style::OverlayKind::DropMarker => {
                target.fill_rect(PixelRect::new(p.x, p.y, 2, lh), self.theme.caret);
            }
        }
    }
}
