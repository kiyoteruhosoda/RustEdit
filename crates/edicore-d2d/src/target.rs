//! Direct2D implementation of `RenderTarget` (spec §7.2 / §7.4).
//!
//! Converts the drawing commands issued by `edicore-render` into Direct2D calls.
//! Text uses only `DrawGlyphRun`; `IDWriteTextLayout` /
//! `ID2D1DeviceContext::DrawText` are not used (spec §7.2).

#![cfg(windows)]

use std::collections::HashMap;

use edicore_render::{GlyphRun, LineKind, PixelPos, PixelRect, RenderTarget, Rgba, TextStyle};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_POINT_2F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1RenderTarget, ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_ALIASED,
    D2D1_CAP_STYLE_FLAT, D2D1_DASH_STYLE_CUSTOM, D2D1_DASH_STYLE_DASH, D2D1_LINE_JOIN_MITER,
    D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_GLYPH_OFFSET, DWRITE_GLYPH_RUN, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PIXEL_GEOMETRY_RGB, DWRITE_RENDERING_MODE_CLEARTYPE_NATURAL_SYMMETRIC,
};

use crate::device::{DeviceResources, PresentParams};
use crate::error::Result;
use crate::font::FontSet;

/// Direct2D backend (spec §7).
pub struct D2dTarget<'a> {
    device: &'a mut DeviceResources,
    font: &'a mut FontSet,
    /// Color → brush cache. Avoids calling `CreateSolidColorBrush` every frame
    brushes: &'a mut HashMap<u32, ID2D1SolidColorBrush>,
    stroke_dash: Option<ID2D1StrokeStyle>,
    stroke_wave: Option<ID2D1StrokeStyle>,
    /// This frame's dirty rects (passed to `Present1` in `end`)
    dirty: Vec<RECT>,
    scroll_rect: Option<RECT>,
    scroll_offset: Option<POINT>,
    /// Error carried over to `end`. Drawing continues after a failure; it is returned at the end
    error: Option<crate::error::D2dError>,
    clip_depth: u32,
}

impl<'a> D2dTarget<'a> {
    /// Assembles the backend for one frame.
    pub fn new(
        device: &'a mut DeviceResources,
        font: &'a mut FontSet,
        brushes: &'a mut HashMap<u32, ID2D1SolidColorBrush>,
    ) -> D2dTarget<'a> {
        D2dTarget {
            device,
            font,
            brushes,
            stroke_dash: None,
            stroke_wave: None,
            dirty: Vec::new(),
            scroll_rect: None,
            scroll_offset: None,
            error: None,
            clip_depth: 0,
        }
    }

    /// Sets the content shift for vertical scrolling (spec §7.5 / E-6).
    pub fn set_scroll(&mut self, rect: PixelRect, dy: i32) {
        self.scroll_rect = Some(to_rect(rect));
        self.scroll_offset = Some(POINT { x: 0, y: dy });
    }

    /// The error that occurred while drawing (if any).
    pub fn take_error(&mut self) -> Option<crate::error::D2dError> {
        self.error.take()
    }

    /// Finalizes and presents the frame.
    pub fn present(&mut self) -> Result<()> {
        if let Some(e) = self.error.take() {
            return Err(e);
        }
        self.device.present(&PresentParams {
            dirty: &self.dirty,
            scroll_rect: self.scroll_rect,
            scroll_offset: self.scroll_offset,
        })
    }

    /// Brush for a color (cached).
    fn brush(&mut self, c: Rgba) -> Option<ID2D1SolidColorBrush> {
        let key = u32::from_be_bytes([c.r, c.g, c.b, c.a]);
        if let Some(b) = self.brushes.get(&key) {
            return Some(b.clone());
        }
        let color = D2D1_COLOR_F {
            r: f32::from(c.r) / 255.0,
            g: f32::from(c.g) / 255.0,
            b: f32::from(c.b) / 255.0,
            a: f32::from(c.a) / 255.0,
        };
        let rt: &ID2D1RenderTarget = &self.device.context;
        // SAFETY: ID2D1DeviceContext inherits from ID2D1RenderTarget, and brush
        // creation is a method of that base interface. We cast to the base and
        // call it (windows-rs does not expose inherited methods automatically).
        let brush: std::result::Result<ID2D1SolidColorBrush, windows::core::Error> =
            unsafe { rt.CreateSolidColorBrush(&color, None) };
        match brush {
            Ok(b) => {
                self.brushes.insert(key, b.clone());
                Some(b)
            }
            Err(e) => {
                self.record(e.into());
                None
            }
        }
    }

    /// Stroke style for a line kind.
    fn stroke_style(&mut self, kind: LineKind) -> Option<ID2D1StrokeStyle> {
        match kind {
            LineKind::Solid => None,
            LineKind::Dash => {
                if self.stroke_dash.is_none() {
                    self.stroke_dash = self.create_stroke(D2D1_DASH_STYLE_DASH, &[]);
                }
                self.stroke_dash.clone()
            }
            LineKind::Wave => {
                // Wavy lines are expensive to draw as Direct2D geometry, so they are
                // approximated with fine dashes (the drawing vocabulary in spec §9.8 is
                // segments and rectangles)
                if self.stroke_wave.is_none() {
                    self.stroke_wave = self.create_stroke(D2D1_DASH_STYLE_CUSTOM, &[1.0, 1.0]);
                }
                self.stroke_wave.clone()
            }
        }
    }

    fn create_stroke(
        &mut self,
        style: windows::Win32::Graphics::Direct2D::D2D1_DASH_STYLE,
        dashes: &[f32],
    ) -> Option<ID2D1StrokeStyle> {
        let props = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_FLAT,
            endCap: D2D1_CAP_STYLE_FLAT,
            dashCap: D2D1_CAP_STYLE_FLAT,
            lineJoin: D2D1_LINE_JOIN_MITER,
            miterLimit: 10.0,
            dashStyle: style,
            dashOffset: 0.0,
        };
        // SAFETY: props is fully initialized above. dashes is either empty or a valid slice.
        let r = unsafe {
            self.device.d2d_device.GetFactory().and_then(|f| {
                f.CreateStrokeStyle(
                    &props,
                    if dashes.is_empty() {
                        None
                    } else {
                        Some(dashes)
                    },
                )
            })
        };
        match r {
            Ok(s) => Some(s),
            Err(e) => {
                self.record(e.into());
                None
            }
        }
    }

    fn record(&mut self, e: crate::error::D2dError) {
        if self.error.is_none() {
            self.error = Some(e);
        }
    }

    /// Draws one glyph run with `DrawGlyphRun` (spec §7.2).
    ///
    /// The advance is the value the renderer computed from the column, used as is. No
    /// font-specific advance, kerning or ligature is applied. `baseline_y` is
    /// the absolute y coordinate of the baseline.
    #[expect(clippy::excessive_nesting, reason = "legacy")]
    fn draw_glyphs(&mut self, x0: i32, baseline_y: i32, run: &GlyphRun<'_>, color: Rgba) {
        let Some(brush) = self.brush(color) else {
            return;
        };
        let baseline = baseline_y as f32;

        // Split into consecutive spans for the primary font and substitute fonts
        let mut segment_start = 0usize;
        let mut segment_face: Option<windows::Win32::Graphics::DirectWrite::IDWriteFontFace> = None;
        let mut glyphs: Vec<u16> = Vec::with_capacity(run.text.chars().count());
        let mut advances: Vec<f32> = Vec::with_capacity(glyphs.capacity());
        let mut x = x0;

        let chars: Vec<char> = run.text.chars().collect();
        for (i, &ch) in chars.iter().enumerate() {
            let adv = run.advances.get(i).copied().unwrap_or(0);
            let primary_glyph = match self.font.glyph_index(ch) {
                Ok(g) => g,
                Err(e) => {
                    self.record(e);
                    0
                }
            };
            // Glyph ID 0 = .notdef → look up a fallback (spec §7.3)
            let (face, glyph) = if primary_glyph == 0 {
                match self.font.fallback_face(ch) {
                    Some(f) => {
                        let mut g = [0u16; 1];
                        let cp = [ch as u32];
                        // SAFETY: Length-1 input/output arrays.
                        let ok = unsafe { f.GetGlyphIndices(cp.as_ptr(), 1, g.as_mut_ptr()) };
                        if ok.is_ok() {
                            (Some(f), g[0])
                        } else {
                            (None, 0)
                        }
                    }
                    None => (None, 0),
                }
            } else {
                (None, primary_glyph)
            };

            let same_face = match (&segment_face, &face) {
                (None, None) => true,
                (Some(a), Some(b)) => a == b,
                _ => false,
            };
            if !same_face && i > segment_start {
                self.flush_run(
                    &mut glyphs,
                    &mut advances,
                    &mut x,
                    baseline,
                    &segment_face,
                    &brush,
                );
                segment_start = i;
            }
            if !same_face {
                segment_face = face;
                segment_start = i;
            }
            glyphs.push(glyph);
            advances.push(adv as f32);
        }
        self.flush_run(
            &mut glyphs,
            &mut advances,
            &mut x,
            baseline,
            &segment_face,
            &brush,
        );
    }

    #[expect(clippy::too_many_arguments, reason = "legacy")]
    fn flush_run(
        &mut self,
        glyphs: &mut Vec<u16>,
        advances: &mut Vec<f32>,
        x: &mut i32,
        baseline: f32,
        face: &Option<windows::Win32::Graphics::DirectWrite::IDWriteFontFace>,
        brush: &ID2D1SolidColorBrush,
    ) {
        if glyphs.is_empty() {
            return;
        }
        let offsets = vec![DWRITE_GLYPH_OFFSET::default(); glyphs.len()];
        let face_ref = face.clone().unwrap_or_else(|| self.font.primary().clone());
        // `fontFace` is a `ManuallyDrop`, so the reference put here is not released
        // automatically. Always drop it by hand after drawing (dropping it while
        // still AddRef'd on every run leaks a COM reference each frame).
        let mut dwrite_run = DWRITE_GLYPH_RUN {
            fontFace: std::mem::ManuallyDrop::new(Some(face_ref)),
            fontEmSize: self.font.em_size(),
            glyphCount: u32::try_from(glyphs.len()).unwrap_or(0),
            glyphIndices: glyphs.as_ptr(),
            glyphAdvances: advances.as_ptr(),
            glyphOffsets: offsets.as_ptr(),
            isSideways: false.into(),
            bidiLevel: 0,
        };
        let baseline_origin = D2D_POINT_2F {
            x: *x as f32,
            // DirectWrite requires a baseline-relative origin
            y: baseline,
        };
        // SAFETY: Every array dwrite_run points to is a local variable that lives for
        // the duration of this call, and the element counts match glyphCount.
        // fontFace is a ManuallyDrop, so it is released explicitly after drawing.
        unsafe {
            let rt: &ID2D1RenderTarget = &self.device.context;
            rt.DrawGlyphRun(
                baseline_origin,
                &dwrite_run,
                brush,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            std::mem::ManuallyDrop::drop(&mut dwrite_run.fontFace);
        }
        *x += advances.iter().sum::<f32>() as i32;
        glyphs.clear();
        advances.clear();
    }

    /// Fixes the rendering parameters (spec §7.4).
    ///
    /// If they depended on system settings, the same document would look different
    /// on each machine. The ClearType settings are fixed explicitly, and antialiasing
    /// is disabled for rectangles (to match the integer grid).
    pub fn configure_rendering(&mut self) {
        // SAFETY: Calls on a valid factory and context.
        unsafe {
            if let Ok(params) = self.font.dwrite().CreateCustomRenderingParams(
                1.8, // gamma
                0.5, // enhanced contrast
                1.0, // ClearType level
                DWRITE_PIXEL_GEOMETRY_RGB,
                DWRITE_RENDERING_MODE_CLEARTYPE_NATURAL_SYMMETRIC,
            ) {
                self.device.context.SetTextRenderingParams(&params);
            }
            self.device
                .context
                .SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
        }
    }
}

impl RenderTarget for D2dTarget<'_> {
    fn begin(&mut self) {
        self.dirty.clear();
        self.error = None;
        self.clip_depth = 0;
        // SAFETY: Valid context. BeginDraw / EndDraw are called as a pair.
        unsafe {
            self.device.context.BeginDraw();
        }
        self.configure_rendering();
    }

    fn end(&mut self, dirty: &[PixelRect]) {
        self.dirty.clear();
        self.dirty.extend(dirty.iter().copied().map(to_rect));
        // Close any clips left open (defensive)
        while self.clip_depth > 0 {
            // SAFETY: PushAxisAlignedClip has been called clip_depth times.
            unsafe { self.device.context.PopAxisAlignedClip() };
            self.clip_depth -= 1;
        }
        // SAFETY: Paired with the BeginDraw in begin().
        let r = unsafe { self.device.context.EndDraw(None, None) };
        if let Err(e) = r {
            self.record(e.into());
        }
    }

    fn fill_rect(&mut self, r: PixelRect, c: Rgba) {
        let Some(brush) = self.brush(c) else {
            return;
        };
        // SAFETY: Valid context and brush.
        unsafe {
            self.device.context.FillRectangle(&to_d2d_rect(r), &brush);
        }
    }

    fn draw_rect(&mut self, r: PixelRect, c: Rgba, width: i32) {
        let Some(brush) = self.brush(c) else {
            return;
        };
        // Draw the border inside the rectangle (so it does not stick out of the integer grid)
        let half = width as f32 / 2.0;
        let rect = D2D_RECT_F {
            left: r.x as f32 + half,
            top: r.y as f32 + half,
            right: r.right() as f32 - half,
            bottom: r.bottom() as f32 - half,
        };
        // SAFETY: Valid context and brush.
        unsafe {
            self.device
                .context
                .DrawRectangle(&rect, &brush, width as f32, None);
        }
    }

    fn draw_line(&mut self, a: PixelPos, b: PixelPos, c: Rgba, kind: LineKind) {
        let Some(brush) = self.brush(c) else {
            return;
        };
        let style = self.stroke_style(kind);
        // Put 1px lines on pixel centers (so they do not blur on the integer grid)
        let p0 = D2D_POINT_2F {
            x: a.x as f32 + 0.5,
            y: a.y as f32 + 0.5,
        };
        let p1 = D2D_POINT_2F {
            x: b.x as f32 + 0.5,
            y: b.y as f32 + 0.5,
        };
        // SAFETY: Valid context, brush and (optional) stroke style.
        unsafe {
            self.device
                .context
                .DrawLine(p0, p1, &brush, 1.0, style.as_ref());
        }
    }

    fn draw_run(&mut self, origin: PixelPos, run: &GlyphRun<'_>, style: &TextStyle) {
        if let Some(bg) = style.bg {
            let width: i32 = run.advances.iter().sum();
            let h = self.font.metrics().line_height;
            self.fill_rect(PixelRect::new(origin.x, origin.y, width, h), bg);
        }
        let fg = style.fg.unwrap_or(Rgba::rgb(0, 0, 0));
        // origin is the line's top-left. Convert it to the baseline-relative origin
        // DirectWrite requires
        let baseline = origin.y + self.font.metrics().baseline;
        self.draw_glyphs(origin.x, baseline, run, fg);
    }

    fn push_clip(&mut self, r: PixelRect) {
        // SAFETY: Called as a pair with PopAxisAlignedClip (tracked by clip_depth).
        unsafe {
            self.device
                .context
                .PushAxisAlignedClip(&to_d2d_rect(r), D2D1_ANTIALIAS_MODE_ALIASED);
        }
        self.clip_depth += 1;
    }

    fn pop_clip(&mut self) {
        if self.clip_depth == 0 {
            return;
        }
        // SAFETY: Paired with push_clip.
        unsafe { self.device.context.PopAxisAlignedClip() };
        self.clip_depth -= 1;
    }
}

fn to_rect(r: PixelRect) -> RECT {
    RECT {
        left: r.x,
        top: r.y,
        right: r.right(),
        bottom: r.bottom(),
    }
}

fn to_d2d_rect(r: PixelRect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x as f32,
        top: r.y as f32,
        right: r.right() as f32,
        bottom: r.bottom() as f32,
    }
}
