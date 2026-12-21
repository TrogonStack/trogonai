use crate::input::ControlInput;

use super::*;

#[test]
fn text_and_paste_carry_their_bytes_through_unchanged() {
    assert_eq!(
        "a\u{0}b".as_bytes().to_vec(),
        encode_write_payload(
            &WritePayload::text("a\u{0}b").expect("bytes fit"),
            CursorKeyMode::Normal
        )
    );
    assert_eq!(
        "café\n".as_bytes().to_vec(),
        encode_write_payload(
            &WritePayload::paste("café\n").expect("bytes fit"),
            CursorKeyMode::Normal
        )
    );
}

#[test]
fn every_named_key_encodes_its_contract_escape_sequence() {
    let keys = vec![
        NamedKey::Enter,
        NamedKey::Tab,
        NamedKey::Escape,
        NamedKey::Backspace,
        NamedKey::Delete,
        NamedKey::Insert,
        NamedKey::ArrowUp,
        NamedKey::ArrowDown,
        NamedKey::ArrowLeft,
        NamedKey::ArrowRight,
        NamedKey::Home,
        NamedKey::End,
        NamedKey::PageUp,
        NamedKey::PageDown,
    ];
    assert_eq!(
        b"\r\t\x1b\x7f\x1b[3~\x1b[2~\x1b[A\x1b[B\x1b[D\x1b[C\x1b[H\x1b[F\x1b[5~\x1b[6~".to_vec(),
        encode_write_payload(&WritePayload::Keys(keys), CursorKeyMode::Normal)
    );
}

#[test]
fn controls_encode_as_their_control_byte_with_question_mark_as_delete() {
    let controls = vec![
        ControlInput::new(b'c').expect("a control character"),
        ControlInput::new(b'?').expect("a control character"),
    ];
    assert_eq!(
        vec![3u8, 0x7f],
        encode_write_payload(&WritePayload::Controls(controls), CursorKeyMode::Normal)
    );
}

#[test]
fn application_mode_changes_only_the_cursor_keys() {
    let cursor = vec![
        NamedKey::ArrowUp,
        NamedKey::ArrowDown,
        NamedKey::ArrowLeft,
        NamedKey::ArrowRight,
        NamedKey::Home,
        NamedKey::End,
    ];
    let payload = WritePayload::Keys(cursor);
    assert!(follows_cursor_key_mode(&payload));
    assert_eq!(
        b"\x1bOA\x1bOB\x1bOD\x1bOC\x1bOH\x1bOF".to_vec(),
        encode_write_payload(&payload, CursorKeyMode::Application)
    );

    let others = WritePayload::Keys(vec![
        NamedKey::Enter,
        NamedKey::Tab,
        NamedKey::Escape,
        NamedKey::Backspace,
        NamedKey::Delete,
        NamedKey::Insert,
        NamedKey::PageUp,
        NamedKey::PageDown,
    ]);
    for payload in [
        others,
        WritePayload::Controls(vec![ControlInput::CTRL_C, ControlInput::CTRL_D]),
        WritePayload::Text("\x1b[A".to_owned()),
    ] {
        assert!(!follows_cursor_key_mode(&payload), "{payload:?}");
        assert_eq!(
            encode_write_payload(&payload, CursorKeyMode::Normal),
            encode_write_payload(&payload, CursorKeyMode::Application)
        );
    }
}
