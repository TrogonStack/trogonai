//! Keypad reports are decoded through the terminal's public input boundary.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use trogonai_harness_input::{Action, MoveIntent, MoveKind, ShortcutAction};
use trogonai_harness_tui::escape_parser::EscapeParser;

fn decoded(sequence: &str) -> Action {
    let mut parser = EscapeParser::default();
    parser.begin();
    let mut action = None;
    for byte in sequence.bytes() {
        assert!(
            action.is_none(),
            "sequence resolved before its final byte: {sequence:?}"
        );
        action = parser.feed(byte);
    }
    assert!(!parser.has_pending(), "sequence remains pending: {sequence:?}");
    action.expect("a complete report produces an action")
}

fn movement(kind: MoveKind, extend: bool) -> Action {
    Action::ComposerShortcut(ShortcutAction::Move(if extend {
        MoveIntent::extending(kind)
    } else {
        MoveIntent::new(kind)
    }))
}

#[test]
fn kitty_keypad_digits_and_operators_type_with_press_repeat_and_lock_states() {
    let characters = b"0123456789./*-+";
    for (offset, &byte) in characters.iter().enumerate() {
        let code = 57399 + offset;
        for modifiers in [1, 2, 65, 129, 193, 194] {
            assert_eq!(decoded(&format!("[{code};{modifiers}u")), Action::RemappedByte(byte));
            for event in [1, 2] {
                assert_eq!(
                    decoded(&format!("[{code};{modifiers}:{event}u")),
                    Action::RemappedByte(byte)
                );
            }
            assert_eq!(decoded(&format!("[{code};{modifiers}:3u")), Action::Ignore);
        }
        assert_eq!(decoded(&format!("[{code}u")), Action::RemappedByte(byte));
    }
    assert_eq!(decoded("[57415u"), Action::RemappedByte(b'='));
}

#[test]
fn application_keypad_digits_operators_and_enter_match_typing() {
    for (&letter, &byte) in b"pqrstuvwxylnjkmoMX".iter().zip(b"0123456789,.*+-/\r=") {
        assert_eq!(decoded(&format!("O{}", char::from(letter))), Action::RemappedByte(byte));
    }
}

#[test]
fn kitty_keypad_navigation_preserves_main_row_modifier_intent() {
    for (code, plain, shifted, control, super_key) in [
        (
            57417,
            Action::CursorLeft,
            MoveKind::CharacterLeft,
            MoveKind::WordLeft,
            MoveKind::LineStart,
        ),
        (
            57418,
            Action::CursorRight,
            MoveKind::CharacterRight,
            MoveKind::WordRight,
            MoveKind::LineEnd,
        ),
        (
            57419,
            Action::CursorUp,
            MoveKind::VisualUp,
            MoveKind::VisualUp,
            MoveKind::DraftStart,
        ),
        (
            57420,
            Action::CursorDown,
            MoveKind::VisualDown,
            MoveKind::VisualDown,
            MoveKind::DraftEnd,
        ),
        (
            57423,
            Action::Home,
            MoveKind::LineStart,
            MoveKind::DraftStart,
            MoveKind::DraftStart,
        ),
        (
            57424,
            Action::End,
            MoveKind::LineEnd,
            MoveKind::DraftEnd,
            MoveKind::DraftEnd,
        ),
    ] {
        assert_eq!(decoded(&format!("[{code}u")), plain);
        assert_eq!(decoded(&format!("[{code};129u")), plain);
        assert_eq!(decoded(&format!("[{code};2:1u")), movement(shifted, true));
        assert_eq!(decoded(&format!("[{code};5:2u")), movement(control, false));
        assert_eq!(decoded(&format!("[{code};9u")), movement(super_key, false));
        assert_eq!(decoded(&format!("[{code};1:3u")), Action::Ignore);
    }
    for (code, main_row) in [
        (57417, "D"),
        (57418, "C"),
        (57419, "A"),
        (57420, "B"),
        (57423, "H"),
        (57424, "F"),
    ] {
        assert_eq!(decoded(&format!("[{code};3u")), decoded(&format!("[1;3{main_row}")));
        assert_eq!(
            decoded(&format!("\u{1b}[{code};1:1u")),
            decoded(&format!("\u{1b}[{main_row}"))
        );
    }
    for (code, action, kind) in [
        (57421, Action::PageUp, MoveKind::PageUp),
        (57422, Action::PageDown, MoveKind::PageDown),
    ] {
        assert_eq!(decoded(&format!("[{code}u")), action);
        assert_eq!(decoded(&format!("[{code};2u")), movement(kind, true));
        assert_eq!(decoded(&format!("[{code};5u")), movement(kind, false));
    }
}

#[test]
fn keypad_enter_and_delete_preserve_submit_newline_and_delete_intent() {
    for modifiers in [1, 2, 3, 5, 9, 129] {
        assert_eq!(
            decoded(&format!("[57414;{modifiers}u")),
            decoded(&format!("[13;{modifiers}u"))
        );
        assert_eq!(
            decoded(&format!("[57426;{modifiers}u")),
            decoded(&format!("[3;{}~", ((modifiers - 1) & 0x3f) + 1))
        );
    }
    assert_eq!(decoded("[57414u"), Action::RemappedByte(b'\r'));
    assert_eq!(decoded("[57426u"), Action::DeleteNext);
}

#[test]
fn unsupported_keypad_modifiers_keys_and_event_types_do_not_type_or_move() {
    for code in [57399, 57409, 57414, 57417, 57421, 57426] {
        for modifiers in [17, 33, 49] {
            assert_eq!(decoded(&format!("[{code};{modifiers}u")), Action::Ignore);
        }
        for event in [0, 3, 4, 12, 21, 99999] {
            assert_eq!(decoded(&format!("[{code};1:{event}u")), Action::Ignore);
        }
    }
    for code in [57399, 57409, 57415] {
        for modifiers in [3, 5, 9] {
            assert_eq!(decoded(&format!("[{code};{modifiers}u")), Action::Ignore);
        }
        assert_eq!(decoded(&format!("\u{1b}[{code}u")), Action::Ignore);
    }
    for code in [57416, 57425, 57427, 57428] {
        assert_eq!(decoded(&format!("[{code}u")), Action::Ignore);
    }
}

#[test]
fn colon_events_preserve_supported_escape_and_main_row_shortcuts() {
    for (report, action) in [
        ("[27;1:1u", Action::Escape),
        ("[27;1:2u", Action::Escape),
        ("[27;1:3u", Action::Ignore),
        ("[13;2:1u", Action::InsertNewline),
        ("[13;3:2u", Action::InsertNewline),
        ("[127;3:1u", Action::DeleteWordLeft),
        ("[57352;5:2u", movement(MoveKind::VisualUp, false)),
        ("[49;1:1u", Action::Ignore),
    ] {
        assert_eq!(decoded(report), action);
    }
}
