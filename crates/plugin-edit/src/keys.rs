//! Keys to editing commands. No egui state, so the table can be tested.

use edicore_view::{DeleteUnit, Motion, ViewCommand};
use egui::{Key, Modifiers};

/// Characters a Tab key indents with and Shift+Tab removes.
pub const TAB: &str = "\t";
/// Characters Shift+Space removes from the start of selected lines: half- and full-width.
pub const SPACES: &str = " \u{3000}";

/// A single half- or full-width space.
#[must_use]
pub fn is_space(text: &str) -> bool {
    let mut chars = text.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if SPACES.contains(c))
}

/// Text typed while several lines are selected: a space (half- or full-width) goes to the
/// start of each of them, anything else replaces the selection as usual.
#[must_use]
pub fn command_for_text(text: String) -> ViewCommand {
    if is_space(&text) {
        ViewCommand::Indent(text)
    } else {
        ViewCommand::InsertText(text)
    }
}

pub fn command_for_key(key: Key, m: Modifiers) -> Option<ViewCommand> {
    let ctrl = m.command || m.ctrl;
    let select = m.shift;
    let motion = |motion| Some(ViewCommand::Move { motion, select });
    match key {
        Key::ArrowLeft if ctrl => motion(Motion::WordLeft),
        Key::ArrowRight if ctrl => motion(Motion::WordRight),
        Key::ArrowLeft => motion(Motion::CharLeft),
        Key::ArrowRight => motion(Motion::CharRight),
        Key::ArrowUp => motion(Motion::LineUp),
        Key::ArrowDown => motion(Motion::LineDown),
        Key::Home if ctrl => motion(Motion::DocStart),
        Key::End if ctrl => motion(Motion::DocEnd),
        Key::Home => motion(Motion::LineStart),
        Key::End => motion(Motion::LineEnd),
        Key::PageUp => motion(Motion::PageUp),
        Key::PageDown => motion(Motion::PageDown),
        Key::Backspace if ctrl => Some(ViewCommand::Delete(DeleteUnit::PrevWord)),
        Key::Backspace => Some(ViewCommand::Delete(DeleteUnit::PrevChar)),
        Key::Delete if ctrl => Some(ViewCommand::Delete(DeleteUnit::NextWord)),
        Key::Delete => Some(ViewCommand::Delete(DeleteUnit::NextChar)),
        Key::Enter if !ctrl => Some(ViewCommand::InsertNewline),
        Key::Tab if !ctrl && !m.shift => Some(ViewCommand::InsertTab),
        Key::Tab if !ctrl => Some(ViewCommand::Unindent(TAB.to_string())),
        Key::Insert if !ctrl && !m.shift => Some(ViewCommand::ToggleOverwrite),
        Key::Z if ctrl && m.shift => Some(ViewCommand::Redo),
        Key::Z if ctrl => Some(ViewCommand::Undo),
        Key::Y if ctrl => Some(ViewCommand::Redo),
        Key::A if ctrl => Some(ViewCommand::SelectAll),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_and_chorded_keys_differ() {
        assert_eq!(
            command_for_key(Key::ArrowLeft, Modifiers::NONE),
            Some(ViewCommand::Move {
                motion: Motion::CharLeft,
                select: false
            })
        );
        assert_eq!(
            command_for_key(Key::ArrowLeft, Modifiers::COMMAND.plus(Modifiers::SHIFT)),
            Some(ViewCommand::Move {
                motion: Motion::WordLeft,
                select: true
            })
        );
        assert_eq!(
            command_for_key(Key::Z, Modifiers::COMMAND),
            Some(ViewCommand::Undo)
        );
        assert_eq!(
            command_for_key(Key::Z, Modifiers::COMMAND.plus(Modifiers::SHIFT)),
            Some(ViewCommand::Redo)
        );
    }

    #[test]
    fn letters_without_ctrl_are_left_to_text_input() {
        assert_eq!(command_for_key(Key::Z, Modifiers::NONE), None);
        assert_eq!(command_for_key(Key::A, Modifiers::SHIFT), None);
    }
}
