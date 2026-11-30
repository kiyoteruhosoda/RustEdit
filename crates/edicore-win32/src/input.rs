//! Translating key input → `ViewCommand` (spec §8.1 / §12 M4).
//!
//! `edicore-view` does not know about key codes. Translation happens only here, so
//! that changes to key bindings stay within this module.
//!
//! This module does not depend on Win32 types (virtual key codes are taken as `u32`),
//! so that the table can be unit-tested without a real machine.

use edicore_view::{DeleteUnit, Motion, ViewCommand};

/// State of the modifier keys.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Modifiers {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

/// Virtual key codes (`VK_*`). The Win32 values are used as is.
pub mod vk {
    pub const BACK: u32 = 0x08;
    pub const TAB: u32 = 0x09;
    pub const RETURN: u32 = 0x0D;
    pub const ESCAPE: u32 = 0x1B;
    pub const PRIOR: u32 = 0x21; // PageUp
    pub const NEXT: u32 = 0x22; // PageDown
    pub const END: u32 = 0x23;
    pub const HOME: u32 = 0x24;
    pub const LEFT: u32 = 0x25;
    pub const UP: u32 = 0x26;
    pub const RIGHT: u32 = 0x27;
    pub const DOWN: u32 = 0x28;
    pub const INSERT: u32 = 0x2D;
    pub const DELETE: u32 = 0x2E;
    pub const KEY_A: u32 = 0x41;
    pub const KEY_C: u32 = 0x43;
    pub const KEY_V: u32 = 0x56;
    pub const KEY_X: u32 = 0x58;
    pub const KEY_Y: u32 = 0x59;
    pub const KEY_Z: u32 = 0x5A;
}

/// Translates `WM_KEYDOWN` into a `ViewCommand`.
///
/// `None` if there is no matching command (the shell passes it on to `DefWindowProc`).
/// Character input is handled by `WM_CHAR`, so it is not handled here.
#[must_use]
pub fn command_for_key(vkey: u32, m: Modifiers) -> Option<ViewCommand> {
    let select = m.shift;

    // Ctrl + key
    if m.ctrl && !m.alt {
        let cmd = match vkey {
            vk::KEY_A => Some(ViewCommand::SelectAll),
            vk::KEY_C => Some(ViewCommand::Copy),
            vk::KEY_X => Some(ViewCommand::Cut),
            vk::KEY_V => Some(ViewCommand::Paste),
            vk::KEY_Z if m.shift => Some(ViewCommand::Redo),
            vk::KEY_Z => Some(ViewCommand::Undo),
            vk::KEY_Y => Some(ViewCommand::Redo),
            vk::LEFT => Some(ViewCommand::Move {
                motion: Motion::WordLeft,
                select,
            }),
            vk::RIGHT => Some(ViewCommand::Move {
                motion: Motion::WordRight,
                select,
            }),
            vk::HOME => Some(ViewCommand::Move {
                motion: Motion::DocStart,
                select,
            }),
            vk::END => Some(ViewCommand::Move {
                motion: Motion::DocEnd,
                select,
            }),
            vk::BACK => Some(ViewCommand::Delete(DeleteUnit::PrevWord)),
            vk::DELETE => Some(ViewCommand::Delete(DeleteUnit::NextWord)),
            vk::UP => Some(ViewCommand::ScrollLines(-1)),
            vk::DOWN => Some(ViewCommand::ScrollLines(1)),
            _ => None,
        };
        if cmd.is_some() {
            return cmd;
        }
    }

    let motion = match vkey {
        vk::LEFT => Some(Motion::CharLeft),
        vk::RIGHT => Some(Motion::CharRight),
        vk::UP => Some(Motion::LineUp),
        vk::DOWN => Some(Motion::LineDown),
        vk::HOME => Some(Motion::LineStart),
        vk::END => Some(Motion::LineEnd),
        vk::PRIOR => Some(Motion::PageUp),
        vk::NEXT => Some(Motion::PageDown),
        _ => None,
    };
    if let Some(motion) = motion {
        return Some(ViewCommand::Move { motion, select });
    }

    match vkey {
        vk::BACK => Some(ViewCommand::Delete(DeleteUnit::PrevChar)),
        vk::DELETE => Some(ViewCommand::Delete(DeleteUnit::NextChar)),
        vk::RETURN => Some(ViewCommand::InsertNewline),
        vk::TAB if !m.ctrl && m.shift => Some(ViewCommand::Unindent("\t".to_string())),
        vk::TAB if !m.ctrl => Some(ViewCommand::InsertTab),
        vk::INSERT if !m.ctrl && !m.shift => Some(ViewCommand::ToggleOverwrite),
        _ => None,
    }
}

/// Translates `WM_CHAR` into a `ViewCommand`.
///
/// Control characters (newline, tab, Backspace, etc.) are already handled on the
/// `WM_KEYDOWN` side, so they are dropped here to prevent double input.
#[must_use]
pub fn command_for_char(ch: char) -> Option<ViewCommand> {
    if ch.is_control() {
        return None;
    }
    Some(ViewCommand::InsertText(ch.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none() -> Modifiers {
        Modifiers::default()
    }

    fn ctrl() -> Modifiers {
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        }
    }

    fn shift() -> Modifiers {
        Modifiers {
            shift: true,
            ..Modifiers::default()
        }
    }

    #[test]
    fn arrows_move_the_caret() {
        assert_eq!(
            command_for_key(vk::LEFT, none()),
            Some(ViewCommand::Move {
                motion: Motion::CharLeft,
                select: false
            })
        );
        assert_eq!(
            command_for_key(vk::DOWN, shift()),
            Some(ViewCommand::Move {
                motion: Motion::LineDown,
                select: true
            })
        );
    }

    #[test]
    fn ctrl_arrows_move_by_word() {
        assert_eq!(
            command_for_key(vk::RIGHT, ctrl()),
            Some(ViewCommand::Move {
                motion: Motion::WordRight,
                select: false
            })
        );
        let both = Modifiers {
            ctrl: true,
            shift: true,
            alt: false,
        };
        assert_eq!(
            command_for_key(vk::LEFT, both),
            Some(ViewCommand::Move {
                motion: Motion::WordLeft,
                select: true
            })
        );
    }

    #[test]
    fn editing_shortcuts() {
        assert_eq!(command_for_key(vk::KEY_C, ctrl()), Some(ViewCommand::Copy));
        assert_eq!(command_for_key(vk::KEY_V, ctrl()), Some(ViewCommand::Paste));
        assert_eq!(command_for_key(vk::KEY_Z, ctrl()), Some(ViewCommand::Undo));
        assert_eq!(command_for_key(vk::KEY_Y, ctrl()), Some(ViewCommand::Redo));
        let ctrl_shift = Modifiers {
            ctrl: true,
            shift: true,
            alt: false,
        };
        assert_eq!(
            command_for_key(vk::KEY_Z, ctrl_shift),
            Some(ViewCommand::Redo)
        );
    }

    #[test]
    fn unmapped_keys_fall_through() {
        assert_eq!(command_for_key(vk::ESCAPE, none()), None);
        assert_eq!(command_for_key(0x70 /* F1 */, none()), None);
    }

    /// Control characters are handled on the `WM_KEYDOWN` side, so `WM_CHAR` drops them.
    #[test]
    fn control_chars_are_dropped_from_wm_char() {
        assert_eq!(command_for_char('\r'), None);
        assert_eq!(command_for_char('\t'), None);
        assert_eq!(command_for_char('\u{8}'), None);
        assert_eq!(
            command_for_char('あ'),
            Some(ViewCommand::InsertText("あ".to_owned()))
        );
    }
}
