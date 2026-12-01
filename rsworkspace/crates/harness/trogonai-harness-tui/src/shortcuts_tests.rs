use super::*;

fn movement(kind: MoveKind) -> ShortcutAction {
    ShortcutAction::Move(MoveIntent::new(kind))
}

#[test]
fn decoded_composer_movements_preserve_selection_extension() {
    let shortcut = ShortcutAction::Move(MoveIntent::extending(MoveKind::WordRight));
    assert_eq!(from_escape_action(Action::ComposerShortcut(shortcut)), Some(shortcut));
}

#[test]
fn control_bytes_map_to_composer_edits() {
    let cases = [
        (1, movement(MoveKind::LineStart)),
        (5, movement(MoveKind::LineEnd)),
        (2, movement(MoveKind::CharacterLeft)),
        (6, movement(MoveKind::CharacterRight)),
        (14, ShortcutAction::HistoryNext),
        (4, ShortcutAction::DeleteForward),
        (11, ShortcutAction::DeleteToLineEnd),
        (21, ShortcutAction::DeleteToLineStart),
        (23, ShortcutAction::DeleteWhitespaceWordLeft),
        (25, ShortcutAction::Yank),
        (31, ShortcutAction::Undo),
        (12, ShortcutAction::Redraw),
        (127, ShortcutAction::DeleteBackward),
        (8, ShortcutAction::DeleteBackward),
        (b'\n', ShortcutAction::InsertNewline),
    ];
    for (byte, expected) in cases {
        assert_eq!(from_control_byte(byte), Some(expected));
    }
}

#[test]
fn focused_editor_controls_keep_cursor_and_deletion_aliases() {
    for byte in [1, 5, 2, 6, 11, 21, 23] {
        assert_eq!(from_focused_editor_control_byte(byte), from_control_byte(byte));
    }
    for byte in [3, 4, 8, 10, 12, 14, 16, 25, 31, 127] {
        assert_eq!(from_focused_editor_control_byte(byte), None);
    }
}

#[test]
fn unsupported_controls_and_escape_actions_are_ignored() {
    for byte in [3, 15, 16, 18, 22, 24, b'\r', b'\t', 0x1b] {
        assert_eq!(from_control_byte(byte), None);
    }
    for action in [
        Action::Escape,
        Action::PasteStart,
        Action::PasteEnd,
        Action::ClearLine,
        Action::ToggleFullTranscript,
        Action::TogglePermissionMode,
        Action::MouseWheel(trogonai_harness_input::MouseWheel::Up),
        Action::RemappedByte(3),
        Action::RemappedByte(15),
        Action::RemappedByte(18),
        Action::RemappedByte(24),
    ] {
        assert_eq!(from_escape_action(action), None);
    }
}

#[test]
fn escape_actions_map_to_composer_edits() {
    let cases = [
        (Action::CursorUp, movement(MoveKind::VisualUp)),
        (Action::CursorDown, movement(MoveKind::VisualDown)),
        (Action::CursorLeft, movement(MoveKind::CharacterLeft)),
        (Action::CursorRight, movement(MoveKind::CharacterRight)),
        (Action::WordLeft, movement(MoveKind::WordLeft)),
        (Action::WordRight, movement(MoveKind::WordRight)),
        (Action::Home, movement(MoveKind::LineStart)),
        (Action::End, movement(MoveKind::LineEnd)),
        (Action::PageUp, movement(MoveKind::PageUp)),
        (Action::PageDown, movement(MoveKind::PageDown)),
        (Action::DeleteNext, ShortcutAction::DeleteForward),
        (Action::DeleteWordLeft, ShortcutAction::DeleteWordLeft),
        (Action::DeleteWordRight, ShortcutAction::DeleteWordRight),
        (Action::DeleteToLineStart, ShortcutAction::DeleteToLineStart),
        (Action::DeleteToLineEnd, ShortcutAction::DeleteToLineEnd),
        (Action::InsertNewline, ShortcutAction::InsertNewline),
        (Action::RemappedByte(2), movement(MoveKind::CharacterLeft)),
        (Action::RemappedByte(6), movement(MoveKind::CharacterRight)),
    ];
    for (action, expected) in cases {
        assert_eq!(from_escape_action(action), Some(expected));
    }
}
