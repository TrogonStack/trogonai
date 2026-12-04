//! Translating terminal controls into layout-independent composer edits.
//!
//! The terminal decoder keeps product-specific routing separate from these fallback edits, so
//! callers can offer the same composer action for a control byte or an escape action.

use trogonai_harness_input::{Action, MoveIntent, MoveKind, ShortcutAction};

fn move_action(kind: MoveKind) -> ShortcutAction {
    ShortcutAction::Move(MoveIntent::new(kind))
}

/// Maps a raw control byte to the composer edit it can request.
#[must_use]
pub fn from_control_byte(byte: u8) -> Option<ShortcutAction> {
    match byte {
        1 => Some(move_action(MoveKind::LineStart)),
        5 => Some(move_action(MoveKind::LineEnd)),
        2 => Some(move_action(MoveKind::CharacterLeft)),
        6 => Some(move_action(MoveKind::CharacterRight)),
        14 => Some(ShortcutAction::HistoryNext),
        4 => Some(ShortcutAction::DeleteForward),
        11 => Some(ShortcutAction::DeleteToLineEnd),
        21 => Some(ShortcutAction::DeleteToLineStart),
        23 => Some(ShortcutAction::DeleteWhitespaceWordLeft),
        25 => Some(ShortcutAction::Yank),
        31 => Some(ShortcutAction::Undo),
        12 => Some(ShortcutAction::Redraw),
        127 | 8 => Some(ShortcutAction::DeleteBackward),
        b'\n' => Some(ShortcutAction::InsertNewline),
        _ => None,
    }
}

/// Maps a control byte to edits supported by a focused editor.
///
/// History, clipboard, redraw and newline controls belong to other routing layers when an
/// editor has focus.
#[must_use]
pub fn from_focused_editor_control_byte(byte: u8) -> Option<ShortcutAction> {
    let action = from_control_byte(byte)?;
    match action {
        ShortcutAction::Move(_)
        | ShortcutAction::DeleteWhitespaceWordLeft
        | ShortcutAction::DeleteToLineStart
        | ShortcutAction::DeleteToLineEnd => Some(action),
        _ => None,
    }
}

/// Maps a decoded terminal escape action to its composer edit.
#[must_use]
pub fn from_escape_action(action: Action) -> Option<ShortcutAction> {
    match action {
        Action::CursorUp => Some(move_action(MoveKind::VisualUp)),
        Action::CursorDown => Some(move_action(MoveKind::VisualDown)),
        Action::CursorLeft => Some(move_action(MoveKind::CharacterLeft)),
        Action::CursorRight => Some(move_action(MoveKind::CharacterRight)),
        Action::WordLeft => Some(move_action(MoveKind::WordLeft)),
        Action::WordRight => Some(move_action(MoveKind::WordRight)),
        Action::Home => Some(move_action(MoveKind::LineStart)),
        Action::End => Some(move_action(MoveKind::LineEnd)),
        Action::PageUp => Some(move_action(MoveKind::PageUp)),
        Action::PageDown => Some(move_action(MoveKind::PageDown)),
        Action::DeleteNext => Some(ShortcutAction::DeleteForward),
        Action::DeleteWordLeft => Some(ShortcutAction::DeleteWordLeft),
        Action::DeleteWordRight => Some(ShortcutAction::DeleteWordRight),
        Action::DeleteToLineStart => Some(ShortcutAction::DeleteToLineStart),
        Action::DeleteToLineEnd => Some(ShortcutAction::DeleteToLineEnd),
        Action::InsertNewline => Some(ShortcutAction::InsertNewline),
        Action::ComposerShortcut(shortcut) => Some(shortcut),
        Action::RemappedByte(byte) => from_control_byte(byte),
        _ => None,
    }
}

#[cfg(test)]
#[path = "shortcuts_tests.rs"]
mod tests;
