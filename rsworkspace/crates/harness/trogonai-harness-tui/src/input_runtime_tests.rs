use core::time::Duration;

use super::*;
use crate::cursor_probe::Protocol;
use trogonai_harness_host::Tracer;
use trogonai_harness_input::{MoveIntent, ShortcutAction};

fn context(now: i64, freeform_selected: bool) -> TerminalDecodeContext {
    TerminalDecodeContext {
        now: UnixMillis::new(now),
        paste_active: false,
        cancel_pending: false,
        question_freeform_selected: freeform_selected,
    }
}

#[test]
fn approval_bytes_translate_to_typed_decision_actions() {
    assert_eq!(approval_action_from_byte(3), Some(ApprovalAction::Deny));
    assert_eq!(approval_action_from_byte(b'\r'), Some(ApprovalAction::Submit));
    assert_eq!(approval_action_from_byte(b'3'), Some(ApprovalAction::Number(2)));
    assert_eq!(approval_action_from_byte(b'x'), Some(ApprovalAction::InsertAscii(b'x')));
    assert_eq!(approval_action_from_byte(0x80), None);
}

#[test]
fn decoded_terminal_input_carries_all_focused_surface_actions() {
    let mut runtime = InputRuntime::default();
    let raw = runtime.decode_terminal_byte(1, context(1, true));
    let Some(TerminalInputEvent::Raw(raw)) = raw.event() else {
        panic!("expected raw input");
    };
    assert_eq!(
        raw.approval_action,
        Some(ApprovalAction::EditDraft(DraftEdit::Move(CursorMove::Start)))
    );
    assert_eq!(
        raw.question_action,
        Some(QuestionAction::EditFreeform(FreeformEdit::Move(CursorMove::Start)))
    );

    let mut escaped = TerminalInputIngress::default();
    for byte in b"\x1bd" {
        escaped = runtime.decode_terminal_byte(*byte, context(2, true));
    }
    let Some(TerminalInputEvent::Action(decoded)) = escaped.event() else {
        panic!("expected decoded input");
    };
    assert_eq!(
        decoded.approval_focused_edit,
        Some(DraftEdit::Delete(Deletion::WordRight))
    );
    assert_eq!(
        decoded.question_action,
        Some(QuestionAction::EditFreeform(FreeformEdit::Delete(Deletion::WordRight)))
    );

    let choice = runtime.decode_terminal_byte(b'3', context(3, false));
    let Some(TerminalInputEvent::Raw(choice)) = choice.event() else {
        panic!("expected choice input");
    };
    assert_eq!(choice.question_action, Some(QuestionAction::SelectOrdinal(2)));

    let freeform = runtime.decode_terminal_byte(b'3', context(4, true));
    let Some(TerminalInputEvent::Raw(freeform)) = freeform.event() else {
        panic!("expected freeform input");
    };
    assert_eq!(
        freeform.question_action,
        TypedCharacter::new('3').map(QuestionAction::Insert)
    );
}

#[test]
fn shifted_vertical_question_moves_change_the_selected_choice() {
    let action = question_action_from_shortcut(ShortcutAction::Move(MoveIntent::extending(MoveKind::VisualUp)), true);
    assert_eq!(action, Some(QuestionAction::MoveChoice(ChoiceDirection::Previous)));
}

#[test]
fn terminal_reply_ownership_precedes_active_paste_transport() {
    let mut monitor = theme_monitor::Monitor::default();
    monitor.start();
    assert_eq!(monitor.take_query_request(Duration::ZERO), None);
    for byte in *b"\x1b[?997;1n" {
        monitor.feed(byte, Duration::from_millis(1), &Tracer::disabled());
    }
    assert_eq!(
        monitor.take_query_request(Duration::from_millis(1_000)),
        Some(theme_monitor::QueryRequest::ResponseFence)
    );
    assert_eq!(terminal_input_owner(&monitor, true), TerminalInputOwner::ThemeMonitor);

    for byte in *b"\x1b[?1;2;4c" {
        assert!(!matches!(
            monitor.feed(byte, Duration::from_millis(1_001), &Tracer::disabled()),
            theme_monitor::FeedResult::Forward(_)
        ));
    }
    assert_eq!(terminal_input_owner(&monitor, true), TerminalInputOwner::Paste);
}

#[test]
fn terminal_runtime_tracks_pending_and_deferred_input_ownership() {
    let mut runtime = InputRuntime::default();
    runtime.decode_terminal_byte(0x1b, context(1, false));
    assert!(runtime.has_pending_terminal_action());
    assert!(runtime.has_pending_terminal_input());
    runtime.reset_escape_decoder();
    assert!(!runtime.has_pending_terminal_input());

    runtime
        .terminal_cursor_probe
        .begin(Protocol::Private, Duration::from_millis(100))
        .expect("the probe is idle");
    assert_eq!(
        runtime.terminal_cursor_probe.feed(0x1b),
        cursor_probe::FeedResult::Pending
    );
    runtime.terminal_cursor_probe.cancel();
    assert_eq!(runtime.take_deferred_terminal_input_byte(), Some(0x1b));
    assert_eq!(
        runtime.consume_deferred_terminal_input_dispatch(),
        Some(DeferredTerminalInputSource::CursorProbe)
    );
    assert_eq!(runtime.consume_deferred_terminal_input_dispatch(), None);
}

#[test]
fn visual_scans_use_the_editors_preferred_column() {
    let mut editor = Editor::new();
    editor.composer_mut().set_text("abcdef\nxy\nabcdef");
    let input_len = editor.composer().len();
    editor.composer_mut().set_cursor(input_len);

    let first = scan_input_cursor_vertical(&editor, Direction::Up, 80, &[]);
    assert_eq!(first.preferred_column, 6);
    let mut composer = editor.composer().clone();
    let entities = editor.entities().clone();
    editor.vertical_mut().apply_target(
        &mut composer,
        &entities,
        first.target.map(|target| target.raw_offset),
        trogonai_harness_input::PreferredColumn::new(first.preferred_column),
    );

    let page = scan_input_cursor_rows(&editor, Direction::Up, 2, 80, &[]);
    assert_eq!(page.total_rows, 3);
}
