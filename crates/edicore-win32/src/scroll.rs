//! Wheel / scroll bar handling (spec §8.1 / §8.4 / E-2).
//!
//! # Keeping line/column snapping (spec §8.4)
//!
//! The scroll position always stays **in units of display lines and columns**. Smooth
//! per-pixel scrolling would push glyphs off the integer grid and blur the drawing (P3).
//! The wheel remainder (rotation smaller than `WHEEL_DELTA`) is carried over in an
//! accumulator, and scrolling happens only once a full line's worth has built up.
//!
//! # Respecting `SPI_GETWHEELSCROLLLINES` (spec §8.1)
//!
//! How many lines one notch scrolls is set by the user's system settings. The value
//! `WHEEL_PAGESCROLL` (`u32::MAX`) means "one screen".

/// Delta value for one wheel notch (`WHEEL_DELTA`).
pub const WHEEL_DELTA: i32 = 120;

/// Value returned by `SPI_GETWHEELSCROLLLINES` meaning "scroll one screen".
pub const WHEEL_PAGESCROLL: u32 = u32::MAX;

/// Wheel rotation accumulator (spec §8.4).
///
/// Keeps the remainder so that line snapping holds even with high-resolution wheels
/// (devices that send deltas smaller than `WHEEL_DELTA`).
#[derive(Clone, Copy, Debug, Default)]
pub struct WheelAccumulator {
    remainder: i32,
}

impl WheelAccumulator {
    #[must_use]
    pub fn new() -> WheelAccumulator {
        WheelAccumulator::default()
    }

    /// Converts a wheel delta into a number of lines.
    ///
    /// - `delta`: high word of `WM_MOUSEWHEEL`'s `wParam` (positive = rolled away = scroll up)
    /// - `lines_per_notch`: the value of `SPI_GETWHEELSCROLLLINES`
    /// - `page_lines`: number of lines in one screen (used for `WHEEL_PAGESCROLL`)
    ///
    /// Returns **the number of lines to scroll** (positive = down). Rolling the wheel away
    /// moves the content up, i.e. the scroll line number decreases, so the sign is flipped.
    pub fn take_lines(&mut self, delta: i32, lines_per_notch: u32, page_lines: u32) -> i32 {
        let per_notch = if lines_per_notch == WHEEL_PAGESCROLL {
            i32::try_from(page_lines.max(1)).unwrap_or(1)
        } else if lines_per_notch == 0 {
            // 0 is the "do not scroll" setting
            return 0;
        } else {
            i32::try_from(lines_per_notch).unwrap_or(3)
        };

        self.remainder += delta * per_notch;
        let lines = self.remainder / WHEEL_DELTA;
        self.remainder -= lines * WHEEL_DELTA;
        // Rolled away (delta > 0) = scroll up
        -lines
    }

    /// Discards the remainder when the direction changes (avoids sluggishness on reversal).
    pub fn reset(&mut self) {
        self.remainder = 0;
    }
}

/// Scroll bar action kind (low word of `WM_VSCROLL` / `WM_HSCROLL`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ScrollAction {
    LineUp,
    LineDown,
    PageUp,
    PageDown,
    /// Thumb drag (position is the high word of `WM_VSCROLL` or from `GetScrollInfo`)
    ThumbTrack(u32),
    Top,
    Bottom,
    /// No corresponding action
    None,
}

impl ScrollAction {
    /// Converts from a `WM_VSCROLL` / `WM_HSCROLL` scroll code.
    #[must_use]
    pub fn from_code(code: u32, thumb_pos: u32) -> ScrollAction {
        // SB_LINEUP=0, SB_LINEDOWN=1, SB_PAGEUP=2, SB_PAGEDOWN=3,
        // SB_THUMBPOSITION=4, SB_THUMBTRACK=5, SB_TOP=6, SB_BOTTOM=7
        match code {
            0 => ScrollAction::LineUp,
            1 => ScrollAction::LineDown,
            2 => ScrollAction::PageUp,
            3 => ScrollAction::PageDown,
            4 | 5 => ScrollAction::ThumbTrack(thumb_pos),
            6 => ScrollAction::Top,
            7 => ScrollAction::Bottom,
            _ => ScrollAction::None,
        }
    }

    /// Computes the new scroll line from the current position (spec §8.4: keep line snapping).
    #[must_use]
    pub fn apply(self, current: u32, page: u32, max: u32) -> u32 {
        let page = page.max(1);
        let next = match self {
            ScrollAction::LineUp => current.saturating_sub(1),
            ScrollAction::LineDown => current.saturating_add(1),
            ScrollAction::PageUp => current.saturating_sub(page),
            ScrollAction::PageDown => current.saturating_add(page),
            ScrollAction::ThumbTrack(pos) => pos,
            ScrollAction::Top => 0,
            ScrollAction::Bottom => max,
            ScrollAction::None => current,
        };
        next.min(max)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_notch_scrolls_configured_lines() {
        let mut acc = WheelAccumulator::new();
        // Away 1 notch, 3-line setting → up 3 lines
        assert_eq!(acc.take_lines(WHEEL_DELTA, 3, 29), -3);
        // Toward 1 notch → down 3 lines
        assert_eq!(acc.take_lines(-WHEEL_DELTA, 3, 29), 3);
    }

    /// High-resolution wheel remainders accumulate and line snapping holds (spec §8.4).
    #[test]
    fn sub_notch_deltas_accumulate() {
        let mut acc = WheelAccumulator::new();
        // Assume WHEEL_DELTA/3 arrives per line (3-line setting)
        assert_eq!(acc.take_lines(WHEEL_DELTA / 3, 3, 29), -1);
        assert_eq!(acc.take_lines(WHEEL_DELTA / 3, 3, 29), -1);
        assert_eq!(acc.take_lines(WHEEL_DELTA / 3, 3, 29), -1);
        // The remainder alone does not scroll
        let mut acc = WheelAccumulator::new();
        assert_eq!(acc.take_lines(10, 1, 29), 0);
        assert_eq!(acc.take_lines(10, 1, 29), 0);
    }

    #[test]
    fn page_scroll_setting_uses_screen_height() {
        let mut acc = WheelAccumulator::new();
        assert_eq!(acc.take_lines(WHEEL_DELTA, WHEEL_PAGESCROLL, 29), -29);
    }

    #[test]
    fn zero_lines_setting_disables_wheel() {
        let mut acc = WheelAccumulator::new();
        assert_eq!(acc.take_lines(WHEEL_DELTA * 5, 0, 29), 0);
    }

    #[test]
    fn scroll_actions_clamp_to_range() {
        assert_eq!(ScrollAction::LineUp.apply(0, 10, 100), 0);
        assert_eq!(ScrollAction::LineDown.apply(99, 10, 100), 100);
        assert_eq!(ScrollAction::LineDown.apply(100, 10, 100), 100);
        assert_eq!(ScrollAction::PageDown.apply(0, 10, 100), 10);
        assert_eq!(ScrollAction::PageUp.apply(5, 10, 100), 0);
        assert_eq!(ScrollAction::Bottom.apply(0, 10, 100), 100);
        assert_eq!(ScrollAction::ThumbTrack(250).apply(0, 10, 100), 100);
    }

    #[test]
    fn scroll_codes_map_to_actions() {
        assert_eq!(ScrollAction::from_code(0, 0), ScrollAction::LineUp);
        assert_eq!(ScrollAction::from_code(3, 0), ScrollAction::PageDown);
        assert_eq!(ScrollAction::from_code(5, 42), ScrollAction::ThumbTrack(42));
        assert_eq!(ScrollAction::from_code(99, 0), ScrollAction::None);
    }
}
