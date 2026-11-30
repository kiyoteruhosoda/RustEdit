//! DirectWrite fonts and glyph cache (spec §7.2 / §7.3 / §5.4).
//!
//! # Enforcing the monospace grid (spec §7.2)
//!
//! `IDWriteTextLayout` / `ID2D1DeviceContext::DrawText` are **not used**.
//! They apply ligatures, kerning and complex shaping, which pushes glyphs off the
//! column grid. Instead, glyph IDs and advances are passed directly to `DrawGlyphRun`,
//! and each advance is always an integer multiple of `char_width`. Whatever the
//! font's real advance, the drawing position matches the column grid.
//!
//! # Computing `FontMetrics` (spec §5.4)
//!
//! `char_width` is the advance of `'0'` (U+0030), rounded to the nearest integer.
//! It is computed only when the font is loaded and when the DPI changes, never otherwise.
//!
//! # Fallback (spec §7.3)
//!
//! Characters for which the primary font has no glyph (glyph ID 0 = `.notdef`) are drawn
//! with a substitute font. The search "tries, in priority order, the fonts that are real
//! candidates in a Japanese environment, and if none matches, scans the whole system font
//! collection"; the result is cached per character.
//!
//! `IDWriteFontFallback::MapCharacters` is not used because it would require
//! implementing `IDWriteTextAnalysisSource` ourselves, which is disproportionately
//! complex for single-character fallback. Searching with `IDWriteFont::HasCharacter`
//! needs no COM object implementation, and its result is deterministic.
//!
//! Substitute fonts' advances are also forced onto the column grid (the advance is
//! the integer value passed in by the renderer, used as is), so columns stay aligned
//! even when emoji or rare kanji are mixed in.

#![cfg(windows)]

use std::collections::HashMap;

use edicore_render::FontMetrics;
use windows::core::PCWSTR;
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteFontCollection, IDWriteFontFace,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_METRICS, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
};

use crate::error::{D2dError, Result};

/// Builds a NUL-terminated UTF-16 string (for Win32 APIs).
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Font set bundling the primary font and its fallbacks.
pub struct FontSet {
    dwrite: IDWriteFactory,
    collection: IDWriteFontCollection,
    /// Primary font
    primary: IDWriteFontFace,
    /// Character → substitute font. `None` records "no substitute was found either"
    fallback_cache: HashMap<char, Option<IDWriteFontFace>>,
    /// Font name (for fallback search and error messages)
    family: String,
    /// em size (physical pixels)
    em_size: f32,
    metrics: FontMetrics,
    /// Character → glyph ID cache (spec §7.3).
    ///
    /// `GetGlyphIndices` is a call across COM, and looking up the visible lines every
    /// frame adds a non-negligible cost. The number of distinct characters levels off
    /// at a few thousand at most, so a plain `HashMap` is enough.
    glyph_cache: HashMap<char, u16>,
}

impl FontSet {
    /// Loads the font and computes `FontMetrics` (spec §5.4).
    ///
    /// `size_pt` is the size in points; `dpi` is the monitor's DPI.
    pub fn new(family: &str, size_pt: f32, dpi: u32) -> Result<FontSet> {
        // SAFETY: Creating the DirectWrite factory. The IID is derived from the type.
        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };

        // SAFETY: Everything below is a call on a valid COM interface.
        let (collection, primary) = unsafe {
            let mut collection: Option<IDWriteFontCollection> = None;
            dwrite.GetSystemFontCollection(&mut collection, false)?;
            let collection = collection.ok_or_else(|| D2dError::FontNotFound(family.to_owned()))?;

            let name = wide(family);
            let mut index = 0u32;
            let mut exists = windows::Win32::Foundation::BOOL::default();
            collection.FindFamilyName(PCWSTR(name.as_ptr()), &mut index, &mut exists)?;
            if !exists.as_bool() {
                return Err(D2dError::FontNotFound(family.to_owned()));
            }
            let font = collection.GetFontFamily(index)?.GetFirstMatchingFont(
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
            )?;
            (collection, font.CreateFontFace()?)
        };

        let em_size = size_pt * dpi as f32 / 72.0;
        let metrics = compute_metrics(&primary, em_size, dpi)?;

        Ok(FontSet {
            dwrite,
            collection,
            primary,
            fallback_cache: HashMap::new(),
            family: family.to_owned(),
            em_size,
            metrics,
            glyph_cache: HashMap::new(),
        })
    }

    #[must_use]
    pub fn metrics(&self) -> FontMetrics {
        self.metrics
    }

    #[must_use]
    pub fn em_size(&self) -> f32 {
        self.em_size
    }

    #[must_use]
    pub fn primary(&self) -> &IDWriteFontFace {
        &self.primary
    }

    #[must_use]
    pub fn family(&self) -> &str {
        &self.family
    }

    /// Recomputation on DPI change (spec §8.3).
    ///
    /// Glyph IDs do not depend on DPI, so the cache is kept.
    pub fn set_dpi(&mut self, size_pt: f32, dpi: u32) -> Result<()> {
        self.em_size = size_pt * dpi as f32 / 72.0;
        self.metrics = compute_metrics(&self.primary, self.em_size, dpi)?;
        Ok(())
    }

    /// The character's glyph ID (primary font). 0 means "no glyph".
    pub fn glyph_index(&mut self, ch: char) -> Result<u16> {
        if let Some(&g) = self.glyph_cache.get(&ch) {
            return Ok(g);
        }
        let cp = [ch as u32];
        let mut glyph = [0u16; 1];
        // SAFETY: Input and output are length-1 stack arrays, and the counts are passed correctly.
        unsafe {
            self.primary
                .GetGlyphIndices(cp.as_ptr(), 1, glyph.as_mut_ptr())?;
        }
        self.glyph_cache.insert(ch, glyph[0]);
        Ok(glyph[0])
    }

    /// Substitute font for a character the primary font has no glyph for (spec §7.3).
    ///
    /// `None` if none is found (the caller draws .notdef). The result is cached
    /// per character, so the scan runs only once per character.
    pub fn fallback_face(&mut self, ch: char) -> Option<IDWriteFontFace> {
        if let Some(cached) = self.fallback_cache.get(&ch) {
            return cached.clone();
        }
        let found = self.search_fallback(ch);
        self.fallback_cache.insert(ch, found.clone());
        found
    }

    /// Searches for a substitute font: preferred candidates first, then a full scan.
    fn search_fallback(&self, ch: char) -> Option<IDWriteFontFace> {
        for family in PREFERRED_FALLBACKS {
            if let Some(face) = self.face_with_char(family, ch) {
                return Some(face);
            }
        }
        // SAFETY: Iterating over a valid font collection.
        unsafe {
            let count = self.collection.GetFontFamilyCount();
            for i in 0..count {
                let Ok(fam) = self.collection.GetFontFamily(i) else {
                    continue;
                };
                let Ok(font) = fam.GetFirstMatchingFont(
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                ) else {
                    continue;
                };
                if font.HasCharacter(ch as u32).is_ok_and(|b| b.as_bool()) {
                    if let Ok(face) = font.CreateFontFace() {
                        return Some(face);
                    }
                }
            }
        }
        None
    }

    /// The font face of the given family, if that family has the character.
    fn face_with_char(&self, family: &str, ch: char) -> Option<IDWriteFontFace> {
        let name = wide(family);
        // SAFETY: name is NUL-terminated and lives for the duration of the call.
        unsafe {
            let mut index = 0u32;
            let mut exists = windows::Win32::Foundation::BOOL::default();
            self.collection
                .FindFamilyName(PCWSTR(name.as_ptr()), &mut index, &mut exists)
                .ok()?;
            if !exists.as_bool() {
                return None;
            }
            let font = self
                .collection
                .GetFontFamily(index)
                .ok()?
                .GetFirstMatchingFont(
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                )
                .ok()?;
            if !font.HasCharacter(ch as u32).ok()?.as_bool() {
                return None;
            }
            font.CreateFontFace().ok()
        }
    }

    /// DirectWrite factory (for creating rendering parameters).
    #[must_use]
    pub fn dwrite(&self) -> &IDWriteFactory {
        &self.dwrite
    }
}

/// Determines the integer grid from the advance of `'0'` (spec §5.4).
fn compute_metrics(face: &IDWriteFontFace, em_size: f32, dpi: u32) -> Result<FontMetrics> {
    let mut font_metrics = DWRITE_FONT_METRICS::default();
    // SAFETY: The output struct was initialized just above.
    unsafe { face.GetMetrics(&mut font_metrics) };
    let units = f32::from(font_metrics.designUnitsPerEm).max(1.0);

    // Design advance of '0'
    let cp = [u32::from(b'0')];
    let mut glyph = [0u16; 1];
    // SAFETY: Length-1 input/output arrays.
    unsafe { face.GetGlyphIndices(cp.as_ptr(), 1, glyph.as_mut_ptr())? };
    let mut glyph_metrics =
        [windows::Win32::Graphics::DirectWrite::DWRITE_GLYPH_METRICS::default(); 1];
    // SAFETY: Measuring a single glyph ID.
    unsafe {
        face.GetDesignGlyphMetrics(glyph.as_ptr(), 1, glyph_metrics.as_mut_ptr(), false)?;
    }

    let advance = glyph_metrics[0].advanceWidth as f32 / units * em_size;
    // Round to the nearest integer column width (P3: integer grid)
    let char_width = advance.round().max(1.0) as i32;

    let ascent = f32::from(font_metrics.ascent) / units * em_size;
    let descent = f32::from(font_metrics.descent) / units * em_size;
    let line_gap = f32::from(font_metrics.lineGap) / units * em_size;
    let line_height = (ascent + descent + line_gap).ceil().max(1.0) as i32;
    let baseline = ascent.ceil() as i32;

    Ok(FontMetrics {
        line_height,
        char_width,
        baseline,
        dpi,
    })
}

/// Fallback fonts that are real candidates in a Japanese environment (in priority order).
///
/// Trying these before the full scan keeps the search for emoji and symbols from
/// costing hundreds of COM calls. Families that do not exist are silently skipped.
const PREFERRED_FALLBACKS: &[&str] = &[
    "Segoe UI Emoji",
    "Segoe UI Symbol",
    "Yu Gothic UI",
    "Meiryo UI",
    "MS Gothic",
    "Microsoft YaHei",
    "Malgun Gothic",
];
