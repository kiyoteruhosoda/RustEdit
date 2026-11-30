//! Handling of `WM_IME_*` (spec §8.2 / E-4).
//!
//! Reads the composition string, clause info and caret position from IMM32 and
//! translates them into `edicore-view`'s [`CompositionUpdate`]. The invariant that **the
//! composition string is never put into the `Document`** is guaranteed by `ImeState`.
//!
//! `ImmSetCandidateWindow` is called only when the caret moves (spec §8.2).
//! Calling it every frame makes the candidate window flicker with some IMEs.

#![cfg(windows)]

use edicore_render::{ImeClauseKind, PixelPos};
use edicore_view::CompositionUpdate;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::Input::Ime::{
    ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, ImmSetCandidateWindow,
    CANDIDATEFORM, CFS_EXCLUDE, GCS_COMPATTR, GCS_COMPSTR, GCS_CURSORPOS, GCS_RESULTSTR, HIMC,
    IME_COMPOSITION_STRING,
};

/// IMM32 clause attributes (`ATTR_*`).
mod attr {
    /// Not converted (default). Not referenced directly; handled by `clause_kind`'s default arm
    #[allow(dead_code)]
    pub const INPUT: u8 = 0x00;
    pub const TARGET_CONVERTED: u8 = 0x01;
    pub const CONVERTED: u8 = 0x02;
    pub const TARGET_NOTCONVERTED: u8 = 0x03;
}

fn clause_kind(a: u8) -> ImeClauseKind {
    match a {
        attr::TARGET_CONVERTED => ImeClauseKind::TargetConverted,
        attr::CONVERTED => ImeClauseKind::Converted,
        attr::TARGET_NOTCONVERTED => ImeClauseKind::TargetNotConverted,
        _ => ImeClauseKind::Input,
    }
}

/// Guard that makes sure the `HIMC` is released.
struct ImcGuard {
    hwnd: HWND,
    himc: HIMC,
}

impl Drop for ImcGuard {
    fn drop(&mut self) {
        // SAFETY: Created only when ImmGetContext succeeded.
        unsafe {
            let _ = ImmReleaseContext(self.hwnd, self.himc);
        }
    }
}

/// Reads the composition state from `WM_IME_COMPOSITION` (`GCS_COMPSTR`).
///
/// `None` if it cannot be read.
#[must_use]
pub fn read_composition(hwnd: HWND) -> Option<CompositionUpdate> {
    // SAFETY: Standard ImmGetContext / ImmGetCompositionStringW sequence.
    // The first call queries the required byte count; the second receives the actual data.
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.is_invalid() {
            return None;
        }
        let _guard = ImcGuard { hwnd, himc };

        let text = read_string(himc, GCS_COMPSTR)?;
        let attrs = read_bytes(himc, GCS_COMPATTR).unwrap_or_default();
        // GCS_CURSORPOS is "the caret position within the composition string, in UTF-16 units"
        let cursor_utf16 = ImmGetCompositionStringW(himc, GCS_CURSORPOS, None, 0).max(0) as usize;

        Some(build_update(&text, &attrs, cursor_utf16))
    }
}

/// Reads the committed string from `WM_IME_COMPOSITION` (`GCS_RESULTSTR`).
#[must_use]
pub fn read_result(hwnd: HWND) -> Option<String> {
    // SAFETY: Same standard sequence as above.
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.is_invalid() {
            return None;
        }
        let _guard = ImcGuard { hwnd, himc };
        read_string(himc, GCS_RESULTSTR).map(|u| String::from_utf16_lossy(&u))
    }
}

/// Makes the candidate window follow the caret position (spec §8.2).
///
/// Call **only when the caret has moved**.
pub fn set_candidate_window(hwnd: HWND, caret: PixelPos, line_height: i32) {
    // SAFETY: CANDIDATEFORM is fully initialized below.
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc.is_invalid() {
            return;
        }
        let _guard = ImcGuard { hwnd, himc };
        let form = CANDIDATEFORM {
            dwIndex: 0,
            dwStyle: CFS_EXCLUDE,
            ptCurrentPos: POINT {
                x: caret.x,
                y: caret.y,
            },
            // Keep the candidate window from overlapping the caret line
            rcArea: RECT {
                left: caret.x,
                top: caret.y,
                right: caret.x + 1,
                bottom: caret.y + line_height,
            },
        };
        let _ = ImmSetCandidateWindow(himc, &form);
    }
}

/// Builds a `CompositionUpdate` from the UTF-16 composition string and clause attributes.
///
/// IMM32's attribute array is in **UTF-16 units** while `CompositionUpdate` ranges are in
/// **UTF-8 bytes**, so they are converted here. Getting this mapping wrong shifts the
/// clause underline for compositions containing surrogate pairs (emoji).
fn build_update(text_utf16: &[u16], attrs: &[u8], cursor_utf16: usize) -> CompositionUpdate {
    let text = String::from_utf16_lossy(text_utf16);

    // UTF-16 unit → UTF-8 byte mapping table (length is the utf16 length + 1)
    let mut utf8_of_utf16 = Vec::with_capacity(text_utf16.len() + 1);
    let mut byte = 0usize;
    for ch in text.chars() {
        for _ in 0..ch.len_utf16() {
            utf8_of_utf16.push(byte);
        }
        byte += ch.len_utf8();
    }
    utf8_of_utf16.push(byte);

    let to_byte = |i: usize| -> u32 {
        let b = utf8_of_utf16
            .get(i.min(utf8_of_utf16.len().saturating_sub(1)))
            .copied()
            .unwrap_or(0);
        u32::try_from(b).unwrap_or(0)
    };

    // Merge runs with the same attribute into one clause
    let mut clauses = Vec::new();
    let mut i = 0usize;
    while i < attrs.len() {
        let kind = clause_kind(attrs[i]);
        let start = i;
        while i < attrs.len() && clause_kind(attrs[i]) == kind {
            i += 1;
        }
        let range = to_byte(start)..to_byte(i);
        if range.start < range.end {
            clauses.push(edicore_render::sources::ImeClause { bytes: range, kind });
        }
    }

    CompositionUpdate {
        text,
        clauses,
        caret_byte: to_byte(cursor_utf16),
    }
}

/// Reads a string of the given kind (`GCS_COMPSTR` / `GCS_RESULTSTR`).
///
/// # Safety
///
/// `himc` must be a valid input context.
unsafe fn read_string(himc: HIMC, kind: IME_COMPOSITION_STRING) -> Option<Vec<u16>> {
    let bytes = ImmGetCompositionStringW(himc, kind, None, 0);
    if bytes <= 0 {
        return None;
    }
    let units = bytes as usize / std::mem::size_of::<u16>();
    let mut buf = vec![0u16; units];
    let written = ImmGetCompositionStringW(
        himc,
        kind,
        Some(buf.as_mut_ptr().cast()),
        u32::try_from(bytes).unwrap_or(0),
    );
    if written <= 0 {
        return None;
    }
    buf.truncate(written as usize / std::mem::size_of::<u16>());
    Some(buf)
}

/// Reads the clause attribute bytes (`GCS_COMPATTR`).
///
/// # Safety
///
/// `himc` must be a valid input context.
unsafe fn read_bytes(himc: HIMC, kind: IME_COMPOSITION_STRING) -> Option<Vec<u8>> {
    let len = ImmGetCompositionStringW(himc, kind, None, 0);
    if len <= 0 {
        return None;
    }
    let mut buf = vec![0u8; len as usize];
    let written = ImmGetCompositionStringW(
        himc,
        kind,
        Some(buf.as_mut_ptr().cast()),
        u32::try_from(len).unwrap_or(0),
    );
    if written <= 0 {
        return None;
    }
    buf.truncate(written as usize);
    Some(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn clauses_are_grouped_by_attribute() {
        // "にほんご": the first 2 characters are converted, the last 2 are the target clause
        let text = utf16("にほんご");
        let attrs = vec![
            attr::CONVERTED,
            attr::CONVERTED,
            attr::TARGET_CONVERTED,
            attr::TARGET_CONVERTED,
        ];
        let u = build_update(&text, &attrs, 4);
        assert_eq!(u.text, "にほんご");
        assert_eq!(u.clauses.len(), 2);
        assert_eq!(u.clauses[0].bytes, 0..6);
        assert_eq!(u.clauses[0].kind, ImeClauseKind::Converted);
        assert_eq!(u.clauses[1].bytes, 6..12);
        assert_eq!(u.clauses[1].kind, ImeClauseKind::TargetConverted);
        assert_eq!(u.caret_byte, 12);
    }

    /// UTF-16 → UTF-8 mapping stays correct even with surrogate pairs.
    #[test]
    fn surrogate_pairs_map_to_correct_byte_offsets() {
        // "a🎉b": 4 units in UTF-16, 6 bytes in UTF-8
        let text = utf16("a🎉b");
        assert_eq!(text.len(), 4);
        let attrs = vec![attr::INPUT; 4];
        let u = build_update(&text, &attrs, 3); // right after the emoji
        assert_eq!(u.text, "a🎉b");
        assert_eq!(u.caret_byte, 5, "a(1) + 🎉(4) = 5 bytes");
        assert_eq!(u.clauses.len(), 1);
        assert_eq!(u.clauses[0].bytes, 0..6);
    }

    #[test]
    fn empty_attributes_produce_no_clauses() {
        let u = build_update(&utf16("あ"), &[], 1);
        assert!(u.clauses.is_empty());
        assert_eq!(u.caret_byte, 3);
    }

    #[test]
    fn cursor_beyond_text_is_clamped() {
        let u = build_update(&utf16("ab"), &[attr::INPUT; 2], 99);
        assert_eq!(u.caret_byte, 2);
    }
}
