//! Incremental terminal escape-parser regression cases.

#![cfg(test)]

use trogonai_harness_input::{
    Action, Modifiers, MousePointer, MousePointerKind, MouseWheel, MoveIntent, MoveKind, ShortcutAction,
};

use crate::escape_parser::EscapeParser;

fn move_action(kind: MoveKind, extends: bool) -> Action {
    Action::ComposerShortcut(ShortcutAction::Move(if extends {
        MoveIntent::extending(kind)
    } else {
        MoveIntent::new(kind)
    }))
}

fn shortcut(action: ShortcutAction) -> Action {
    Action::ComposerShortcut(action)
}

fn expect(sequence: &[u8], expected: Action) {
    let mut parser = EscapeParser::default();
    parser.begin();
    for (index, byte) in sequence.iter().copied().enumerate() {
        let result = parser.feed(byte);
        if index + 1 < sequence.len() {
            assert_eq!(result, None, "sequence completed too early at byte {index}");
            assert!(parser.has_pending(), "sequence lost pending state at byte {index}");
        } else {
            assert_eq!(result, Some(expected));
            assert!(!parser.has_pending());
        }
    }
}

macro_rules! sequence_test {
    ($name:ident, $sequence:expr, $expected:expr) => {
        #[test]
        fn $name() {
            expect($sequence, $expected);
        }
    };
}

#[test]
fn input_escape_parser_separates_plain_up_down_from_history_arrows() {
    for (sequence, expected) in [
        (b"[A".as_slice(), Action::CursorUp),
        (b"[B".as_slice(), Action::CursorDown),
        (b"OA".as_slice(), Action::CursorUp),
        (b"OB".as_slice(), Action::CursorDown),
        (b"[1;1A".as_slice(), Action::CursorUp),
        (b"[1;1B".as_slice(), Action::CursorDown),
        (b"[57352;1u".as_slice(), Action::CursorUp),
        (b"[57353;1u".as_slice(), Action::CursorDown),
        (b"[57352u".as_slice(), Action::CursorUp),
        (b"[57353u".as_slice(), Action::CursorDown),
    ] {
        expect(sequence, expected);
    }
}

#[test]
fn input_escape_parser_recognizes_unmodified_kitty_escape() {
    expect(b"[27u", Action::Escape);
    expect(b"[27;1u", Action::Escape);
    expect(b"[27;1:1u", Action::Escape);
    expect(b"[27;1:2u", Action::Escape);
    expect(b"[27;1:3u", Action::Ignore);
    // Ghostty reports Num Lock as modifier 128 and Caps Lock as 64.
    expect(b"[27;129u", Action::Escape);
    expect(b"[27;129:1u", Action::Escape);
    expect(b"[27;65u", Action::Escape);
    expect(b"[27;65:1u", Action::Escape);
}

#[test]
fn input_escape_parser_ignores_complete_unknown_csi_and_ss3_sequences() {
    expect(b"[I", Action::Ignore);
    expect(b"[1;2R", Action::Ignore);
    expect(b"[>0q", Action::Ignore);
    expect(b"O1;2P", Action::Ignore);
}

#[test]
fn input_escape_parser_keeps_an_unknown_control_sequence_pending_until_its_final_byte() {
    let mut parser = EscapeParser::default();
    parser.begin();
    for byte in *b"[>0" {
        assert_eq!(parser.feed(byte), None);
    }
    assert!(parser.is_control_sequence_discard());
    assert_eq!(parser.feed(b'q'), Some(Action::Ignore));
    assert!(!parser.has_pending());
}

#[test]
fn input_escape_parser_treats_ctrl_enter_as_ordinary_submit() {
    expect(b"[13;5u", Action::RemappedByte(b'\r'));
}

#[test]
fn input_escape_parser_resolves_unmodified_kitty_backspace_to_a_delete_byte() {
    for (sequence, expected) in [
        (b"[127u".as_slice(), Action::RemappedByte(127)),
        (b"[127;1u".as_slice(), Action::RemappedByte(127)),
        (b"[127;3u".as_slice(), Action::DeleteWordLeft),
        (b"[127;9u".as_slice(), Action::DeleteToLineStart),
        (b"[13u".as_slice(), Action::RemappedByte(b'\r')),
        (b"[13;1u".as_slice(), Action::RemappedByte(b'\r')),
        (b"[9u".as_slice(), Action::RemappedByte(b'\t')),
        (b"[9;1u".as_slice(), Action::RemappedByte(b'\t')),
    ] {
        expect(sequence, expected);
    }
}

#[test]
fn input_escape_parser_resolves_unmapped_single_parameter_csi_u_to_ignore() {
    expect(b"[49u", Action::Ignore);
    expect(b"[111u", Action::Ignore);
}

#[test]
fn input_escape_parser_preserves_modified_arrow_intent() {
    expect(b"[57352;2u", move_action(MoveKind::VisualUp, true));
    expect(b"[57352;3u", move_action(MoveKind::ParagraphUp, false));
    expect(b"[57353;5u", move_action(MoveKind::VisualDown, false));
    expect(b"[57353;9u", move_action(MoveKind::DraftEnd, false));
    expect(b"[1;4D", move_action(MoveKind::WordLeft, true));
}

#[test]
fn input_escape_parser_preserves_double_escape_meta_behavior() {
    expect(b"\x1b[A", move_action(MoveKind::ParagraphUp, false));
    expect(b"\x1b[B", move_action(MoveKind::ParagraphDown, false));
    expect(b"\x1bOA", move_action(MoveKind::ParagraphUp, false));
    expect(b"\x1bOB", move_action(MoveKind::ParagraphDown, false));
    expect(b"\x1b[D", move_action(MoveKind::WordLeft, false));
    expect(b"\x1b[C", move_action(MoveKind::WordRight, false));
    expect(b"\x1bb", Action::WordLeft);
    expect(b"\x1bd", shortcut(ShortcutAction::DeleteWordRight));
    let mut parser = EscapeParser::default();
    parser.begin();
    assert_eq!(parser.feed(0x1b), None);
    parser.reset();
    parser.begin();
    assert_eq!(parser.feed(b'['), None);
    assert_eq!(parser.feed(b'A'), Some(Action::CursorUp));
}

#[test]
fn input_escape_parser_handles_alt_d_as_delete_word_right() {
    expect(b"d", shortcut(ShortcutAction::DeleteWordRight));
    expect(b"[100;3u", Action::DeleteWordRight);
    expect(b"[27;3;100~", Action::DeleteWordRight);
}

#[test]
fn input_escape_parser_handles_kitty_alt_b_and_alt_f_as_word_navigation() {
    expect(b"[98;3u", Action::WordLeft);
    expect(b"[102;3u", Action::WordRight);
}

#[test]
fn input_escape_parser_preserves_shift_on_enhanced_control_and_alt_movement_aliases() {
    for (sequence, expected) in [
        (b"[97;6u".as_slice(), move_action(MoveKind::LineStart, true)),
        (b"[27;6;97~".as_slice(), move_action(MoveKind::LineStart, true)),
        (b"[98;6u".as_slice(), move_action(MoveKind::CharacterLeft, true)),
        (b"[27;6;98~".as_slice(), move_action(MoveKind::CharacterLeft, true)),
        (b"[101;6u".as_slice(), move_action(MoveKind::LineEnd, true)),
        (b"[27;6;101~".as_slice(), move_action(MoveKind::LineEnd, true)),
        (b"[102;6u".as_slice(), move_action(MoveKind::CharacterRight, true)),
        (b"[27;6;102~".as_slice(), move_action(MoveKind::CharacterRight, true)),
        (b"[98;4u".as_slice(), move_action(MoveKind::WordLeft, true)),
        (b"[27;4;98~".as_slice(), move_action(MoveKind::WordLeft, true)),
        (b"[102;4u".as_slice(), move_action(MoveKind::WordRight, true)),
        (b"[27;4;102~".as_slice(), move_action(MoveKind::WordRight, true)),
    ] {
        expect(sequence, expected);
    }
}

#[test]
fn input_escape_parser_handles_plain_csi_cursor_arrows() {
    for (sequence, expected) in [
        (b"[A".as_slice(), Action::CursorUp),
        (b"[B".as_slice(), Action::CursorDown),
    ] {
        expect(sequence, expected);
    }
}

#[test]
fn input_escape_parser_handles_plain_ss3_cursor_arrows() {
    for (sequence, expected) in [
        (b"OA".as_slice(), Action::CursorUp),
        (b"OB".as_slice(), Action::CursorDown),
    ] {
        expect(sequence, expected);
    }
}

#[test]
fn input_escape_parser_handles_cursor_movement_and_delete() {
    expect(b"[D", Action::CursorLeft);
    expect(b"[C", Action::CursorRight);
    expect(b"[H", Action::Home);
    expect(b"[3~", Action::DeleteNext);
}

#[test]
fn input_escape_parser_handles_page_navigation() {
    expect(b"[5~", Action::PageUp);
    expect(b"[6~", Action::PageDown);
}

#[test]
fn input_escape_parser_handles_sgr_mouse_wheel_events() {
    let mut state = EscapeParser::default();
    state.begin();
    for byte in b"[<64" {
        assert_eq!(state.feed(*byte), None);
    }
    assert!(state.is_mouse_report_payload());

    expect(b"[<64;12;7M", Action::MouseWheel(MouseWheel::Up));
    expect(b"[<65;12;7M", Action::MouseWheel(MouseWheel::Down));
}

#[test]
fn input_escape_parser_preserves_sgr_left_pointer_actions() {
    for (sequence, kind, column, row) in [
        (b"[<0;12;7M".as_slice(), MousePointerKind::Press, 12, 7),
        (b"[<32;15;8M".as_slice(), MousePointerKind::Drag, 15, 8),
        (b"[<0;15;8m".as_slice(), MousePointerKind::Release, 15, 8),
    ] {
        expect(
            sequence,
            Action::MousePointer(MousePointer {
                kind,
                column,
                row,
                modifiers: Modifiers::default(),
            }),
        );
    }
}

#[test]
fn input_escape_parser_handles_legacy_x10_mouse_reports() {
    let mut state = EscapeParser::default();
    state.begin();
    assert_eq!(state.feed(b'['), None);
    assert_eq!(state.feed(b'M'), None);
    assert!(state.is_legacy_x10_payload());

    expect(b"[M\x60\x2a\x25", Action::MouseWheel(MouseWheel::Up));
    expect(b"[M\x61\x2a\x25", Action::MouseWheel(MouseWheel::Down));
    expect(b"[M\x20\x2a\x25", Action::Ignore);
    expect(b"[M\x1b\x2a\x25", Action::Ignore);
}

#[test]
fn input_escape_parser_bounds_expired_sgr_and_x10_mouse_report_tails() {
    let mut parser = EscapeParser::default();
    parser.begin();
    for byte in b"[<64;79" {
        assert_eq!(parser.feed(*byte), None);
        assert!(parser.has_pending());
    }
    assert!(parser.begin_mouse_report_discard());
    assert!(parser.is_mouse_report_discard());
    for byte in b";12" {
        assert_eq!(
            parser.consume_mouse_report_discard_byte(*byte),
            crate::escape_parser::MouseReportDiscardResult::Pending
        );
    }
    assert_eq!(
        parser.consume_mouse_report_discard_byte(b'M'),
        crate::escape_parser::MouseReportDiscardResult::ReportEnd
    );
    assert!(!parser.has_pending());

    parser.reset();
    parser.begin();
    for byte in b"[<" {
        assert_eq!(parser.feed(*byte), None);
    }
    assert!(parser.begin_mouse_report_discard());
    for index in 0..18 {
        let expected = if index == 17 {
            crate::escape_parser::MouseReportDiscardResult::Bound
        } else {
            crate::escape_parser::MouseReportDiscardResult::Pending
        };
        assert_eq!(parser.consume_mouse_report_discard_byte(b'x'), expected);
    }
    assert!(!parser.has_pending());

    parser.reset();
    parser.begin();
    for byte in b"[M" {
        assert_eq!(parser.feed(*byte), None);
    }
    assert!(parser.begin_mouse_report_discard());
    assert_eq!(
        parser.consume_mouse_report_discard_byte(b'\x60'),
        crate::escape_parser::MouseReportDiscardResult::Pending
    );
    assert_eq!(
        parser.consume_mouse_report_discard_byte(b'\x2a'),
        crate::escape_parser::MouseReportDiscardResult::Pending
    );
    assert_eq!(
        parser.consume_mouse_report_discard_byte(b'\x25'),
        crate::escape_parser::MouseReportDiscardResult::Bound
    );
    assert!(!parser.has_pending());
}

#[test]
fn input_escape_parser_keeps_discarded_control_sequence_digits_pending() {
    let mut parser = EscapeParser::default();
    parser.begin();
    for byte in b"[?12" {
        assert_eq!(parser.feed(*byte), None);
    }
    assert!(parser.is_control_sequence_discard());
    assert_eq!(parser.feed(b'h'), Some(Action::Ignore));
    assert!(!parser.has_pending());
}

#[test]
fn input_escape_parser_restarts_from_an_expired_mouse_report_on_escape() {
    let mut parser = EscapeParser::default();
    parser.begin();
    for byte in b"[<64" {
        assert_eq!(parser.feed(*byte), None);
    }
    assert!(parser.begin_mouse_report_discard());
    assert_eq!(
        parser.consume_mouse_report_discard_byte(0x1b),
        crate::escape_parser::MouseReportDiscardResult::Restart
    );
    assert!(parser.has_pending());
}

sequence_test!(
    input_escape_parser_handles_alt_enter_as_insert_newline,
    b"\r",
    Action::InsertNewline
);

#[test]
fn input_escape_parser_handles_enhanced_alt_enter_as_insert_newline() {
    expect(b"[13;3u", Action::InsertNewline);
    expect(b"[27;3;13~", Action::InsertNewline);
}

sequence_test!(
    input_escape_parser_handles_shift_enter_csi_u_sequence,
    b"[13;2u",
    Action::InsertNewline
);

#[test]
fn input_escape_parser_preserves_encoded_shift_space_as_text() {
    expect(b"[32;2u", Action::RemappedByte(b' '));
    expect(b"[27;2;32~", Action::RemappedByte(b' '));
}

#[test]
fn input_escape_parser_handles_shift_tab_sequences() {
    for sequence in [b"[Z".as_slice(), b"[1;2Z", b"[9;2u", b"[27;2;9~"] {
        expect(sequence, Action::TogglePermissionMode);
    }
}

sequence_test!(
    input_escape_parser_handles_modify_other_keys_shift_enter_sequence,
    b"[27;2;13~",
    Action::InsertNewline
);

#[test]
fn input_escape_parser_handles_delivered_command_editing_shortcuts() {
    for (sequence, expected) in [
        (b"[97;9u".as_slice(), shortcut(ShortcutAction::SelectAll)),
        (b"[99;9u".as_slice(), shortcut(ShortcutAction::CopySelection)),
        (b"[120;9u".as_slice(), shortcut(ShortcutAction::CutSelection)),
        (b"[122;9u".as_slice(), shortcut(ShortcutAction::Undo)),
        (b"[122;10u".as_slice(), shortcut(ShortcutAction::Redo)),
        (b"[95;5u".as_slice(), Action::RemappedByte(31)),
        (b"[27;9;97~".as_slice(), shortcut(ShortcutAction::SelectAll)),
        (b"[27;9;99~".as_slice(), shortcut(ShortcutAction::CopySelection)),
        (b"[27;9;120~".as_slice(), shortcut(ShortcutAction::CutSelection)),
        (b"[27;9;122~".as_slice(), shortcut(ShortcutAction::Undo)),
        (b"[27;10;122~".as_slice(), shortcut(ShortcutAction::Redo)),
        (b"[27;5;95~".as_slice(), Action::RemappedByte(31)),
    ] {
        expect(sequence, expected);
    }
}

sequence_test!(
    input_escape_parser_decodes_bracketed_paste_start_esc_200,
    b"[200~",
    Action::PasteStart
);
sequence_test!(
    input_escape_parser_decodes_bracketed_paste_end_esc_201,
    b"[201~",
    Action::PasteEnd
);

#[test]
fn input_escape_parser_only_accepts_canonical_paste_markers() {
    for (sequence, expected) in [
        (b"[200~".as_slice(), Action::PasteStart),
        (b"[201~".as_slice(), Action::PasteEnd),
        (b"[0200~".as_slice(), Action::Ignore),
        (b"[00200~".as_slice(), Action::Ignore),
        (b"[0201~".as_slice(), Action::Ignore),
        (b"[200;1~".as_slice(), Action::Ignore),
        (b"[201;1~".as_slice(), Action::Ignore),
    ] {
        expect(sequence, expected);
    }
}

#[test]
fn input_escape_parser_ignores_long_leading_zero_paste_marker_without_overflowing_digit_count() {
    let mut sequence = b"[".to_vec();
    sequence.extend(std::iter::repeat_n(b'0', 65_539));
    sequence.extend_from_slice(b"200~");
    let mut parser = EscapeParser::default();
    parser.begin();
    for byte in &sequence[..sequence.len() - 4] {
        assert_eq!(parser.feed(*byte), None);
    }
    for byte in b"200" {
        assert_eq!(parser.feed(*byte), None);
    }
    assert_eq!(parser.feed(b'~'), Some(Action::Ignore));
    assert!(!parser.has_pending());
}

#[test]
fn input_escape_parser_ignores_long_parameterized_false_paste_start_without_overflowing() {
    let mut parser = EscapeParser::default();
    parser.begin();
    for byte in b"[200;999999" {
        assert_eq!(parser.feed(*byte), None);
    }
    assert_eq!(parser.feed(b'~'), Some(Action::Ignore));
    assert!(!parser.has_pending());
}

#[test]
fn input_escape_parser_ignores_long_third_csi_parameter_without_overflowing() {
    let mut parser = EscapeParser::default();
    parser.begin();
    for byte in b"[27;2;999999" {
        assert_eq!(parser.feed(*byte), None);
    }
    assert_eq!(parser.feed(b'~'), Some(Action::Ignore));
    assert!(!parser.has_pending());
}

#[test]
fn input_escape_parser_rearms_on_fresh_escape_after_incomplete_sequence() {
    let mut parser = EscapeParser::default();
    parser.begin();
    assert_eq!(parser.feed(b'['), None);
    assert_eq!(parser.feed(b'2'), None);
    assert_eq!(parser.feed(b'0'), None);
    assert_eq!(parser.feed(0x1b), None);
    assert!(parser.has_pending());
    assert_eq!(parser.feed(b'['), None);
    assert_eq!(parser.feed(b'2'), None);
    assert_eq!(parser.feed(b'0'), None);
    assert_eq!(parser.feed(b'0'), None);
    assert_eq!(parser.feed(b'~'), Some(Action::PasteStart));
}

sequence_test!(
    input_escape_parser_handles_ctrl_c_csi_u_sequence,
    b"[99;5u",
    Action::RemappedByte(3)
);
sequence_test!(
    input_escape_parser_handles_ctrl_v_csi_u_sequence,
    b"[118;5u",
    Action::RemappedByte(22)
);

#[test]
fn input_escape_parser_admits_raw_ctrl_o_control_byte() {
    assert_eq!(
        crate::escape_parser::control_byte_feature_action(15),
        Some(Action::ToggleFullTranscript)
    );
    assert_eq!(crate::escape_parser::control_byte_feature_action(3), None);
}

#[test]
fn input_escape_parser_admits_raw_ctrl_p_control_byte() {
    assert_eq!(
        crate::escape_parser::control_byte_feature_action(16),
        Some(Action::OpenModelCatalog)
    );
    assert_eq!(crate::escape_parser::control_byte_feature_action(14), None);
}

sequence_test!(
    input_escape_parser_handles_ctrl_o_csi_u_sequence,
    b"[111;5u",
    Action::ToggleFullTranscript
);
sequence_test!(input_escape_parser_ignores_meta_o, b"o", Action::Ignore);
#[test]
fn input_escape_parser_rejects_ctrl_meta_o_csi_u_sequence() {
    let mut parser = EscapeParser::default();
    parser.begin();
    for byte in b"[111;7" {
        assert_eq!(parser.feed(*byte), None);
    }
    assert_eq!(parser.feed(b'u'), Some(Action::Ignore));
}

#[test]
fn input_escape_parser_handles_modify_other_keys_ctrl_o() {
    let mut parser = EscapeParser::default();
    parser.begin();
    for byte in b"[27;5;111" {
        assert_eq!(parser.feed(*byte), None);
    }
    assert_eq!(parser.feed(b'~'), Some(Action::ToggleFullTranscript));
}

sequence_test!(input_escape_parser_handles_esc_b_as_word_left, b"b", Action::WordLeft);
sequence_test!(input_escape_parser_handles_esc_f_as_word_right, b"f", Action::WordRight);

#[test]
fn input_escape_parser_handles_alt_arrow_as_word_jump() {
    expect(b"[1;3D", move_action(MoveKind::WordLeft, false));
    expect(b"[1;3C", move_action(MoveKind::WordRight, false));
}

sequence_test!(
    input_escape_parser_handles_double_esc_as_meta_prefix_for_arrows,
    b"\x1b[A",
    move_action(MoveKind::ParagraphUp, false)
);
sequence_test!(
    input_escape_parser_handles_double_esc_meta_prefix_for_down_arrow,
    b"\x1b[B",
    move_action(MoveKind::ParagraphDown, false)
);
sequence_test!(
    input_escape_parser_handles_esc_0x7f_as_delete_word_left,
    b"\x7f",
    Action::DeleteWordLeft
);
sequence_test!(
    input_escape_parser_handles_esc_0x08_as_delete_word_left,
    b"\x08",
    Action::DeleteWordLeft
);
sequence_test!(
    input_escape_parser_handles_alt_delete_as_delete_word_right,
    b"[3;3~",
    Action::DeleteWordRight
);
sequence_test!(
    input_escape_parser_still_returns_delete_next_for_plain_csi_3,
    b"[3~",
    Action::DeleteNext
);
sequence_test!(
    input_escape_parser_handles_alt_backspace_kitty_as_delete_word_left,
    b"[127;3u",
    Action::DeleteWordLeft
);
#[test]
fn input_escape_parser_maps_ctrl_backspace_to_word_deletion() {
    for sequence in [
        b"[127;5u".as_slice(),
        b"[127;6u".as_slice(),
        b"[127;69u".as_slice(),
        b"[127;133u".as_slice(),
        b"[127;5:1u".as_slice(),
        b"[127;5:2u".as_slice(),
        b"[27;5;127~".as_slice(),
    ] {
        expect(sequence, Action::DeleteWordLeft);
    }
    expect(b"[127;5:3u", Action::Ignore);
    expect(b"[127;13u", Action::DeleteToLineStart);
}

sequence_test!(
    input_escape_parser_handles_cmd_backspace_as_delete_to_line_start,
    b"[127;9u",
    Action::DeleteToLineStart
);
sequence_test!(
    input_escape_parser_handles_cmd_fn_delete_as_delete_to_line_end,
    b"[3;9~",
    Action::DeleteToLineEnd
);

#[test]
fn input_escape_parser_remaps_kitty_ctrl_u_and_ctrl_k() {
    for (sequence, expected) in [
        (b"[117;5u".as_slice(), Action::RemappedByte(21)),
        (b"[107;5u".as_slice(), Action::RemappedByte(11)),
        (b"[119;5u".as_slice(), Action::RemappedByte(23)),
    ] {
        expect(sequence, expected);
    }
}

#[test]
fn input_escape_parser_preserves_existing_tilde_terminated_function_keys() {
    for (sequence, expected) in [
        (b"[1~".as_slice(), Action::Home),
        (b"[3~".as_slice(), Action::DeleteNext),
        (b"[4~".as_slice(), Action::End),
        (b"[7~".as_slice(), Action::Home),
        (b"[8~".as_slice(), Action::End),
    ] {
        expect(sequence, expected);
    }
}

#[test]
fn input_escape_parser_handles_cmd_arrow_as_home_end() {
    expect(b"[1;9D", move_action(MoveKind::LineStart, false));
    expect(b"[1;9C", move_action(MoveKind::LineEnd, false));
    expect(b"[1;9A", move_action(MoveKind::DraftStart, false));
    expect(b"[1;9B", move_action(MoveKind::DraftEnd, false));
}

sequence_test!(
    input_escape_parser_handles_cmd_r_as_all_session_resume_picker,
    b"[114;9u",
    Action::OpenAllSessions
);

#[test]
fn input_escape_parser_handles_ctrl_a_ctrl_e_via_kitty_protocol() {
    expect(b"[97;5u", Action::RemappedByte(1));
    expect(b"[101;5u", Action::RemappedByte(5));
}

#[test]
fn input_escape_parser_handles_ctrl_arrow_as_word_jump() {
    expect(b"[1;5D", move_action(MoveKind::WordLeft, false));
    expect(b"[1;5C", move_action(MoveKind::WordRight, false));
}
