use super::*;
use trogonai_harness_input::ShortcutAction;

fn context(now: i64, cancel_pending: bool) -> TerminalDecodeContext {
    TerminalDecodeContext {
        now: UnixMillis::new(now),
        paste_active: false,
        cancel_pending,
        question_freeform_selected: false,
    }
}

fn decoded(ingress: TerminalInputIngress) -> DecodedTerminalAction {
    let Some(TerminalInputEvent::Action(action)) = ingress.event() else {
        panic!("expected action, got {:?}", ingress.event());
    };
    action
}

#[test]
fn plain_byte_carries_composer_fallback_without_consuming_product_routing() {
    let mut decoder = TerminalActionDecoder::default();
    let ingress = decoder.feed(11, context(1, false));
    let Some(TerminalInputEvent::Raw(raw)) = ingress.event() else {
        panic!("expected raw input");
    };
    assert_eq!(raw.byte, 11);
    assert_eq!(raw.composer_shortcut, Some(ShortcutAction::DeleteToLineEnd));
    assert_eq!(raw.approval_action, None);
    assert_eq!(raw.question_action, None);
}

#[test]
fn bare_escape_control_replay_preserves_event_order() {
    let mut decoder = TerminalActionDecoder::default();
    decoder.feed(0x1b, context(1, true));
    let ingress = decoder.feed(3, context(2, true));
    let action = decoded(ingress);
    assert_eq!(action.action, Action::Escape);
    assert!(action.cancel_pending);
    assert_eq!(ingress.replay_byte_after_routing(), Some(3));
}

#[test]
fn escape_timeout_emits_one_semantic_action() {
    let mut decoder = TerminalActionDecoder::default();
    decoder.feed(0x1b, context(1, true));
    let action = decoded(decoder.flush(UnixMillis::new(31), 30, false));
    assert_eq!(action.action, Action::Escape);
    assert!(action.cancel_pending);
    assert!(!decoder.has_pending());
    assert_eq!(
        decoder.flush(UnixMillis::new(32), 30, false),
        TerminalInputIngress::default()
    );
}

#[test]
fn active_paste_bypasses_decoding_and_preserves_pending_text_ownership() {
    let mut decoder = TerminalActionDecoder::default();
    let ingress = decoder.feed(
        0x1b,
        TerminalDecodeContext {
            paste_active: true,
            ..context(1, true)
        },
    );
    assert_eq!(ingress.event(), Some(TerminalInputEvent::PasteByte(0x1b)));
    assert!(!ingress.interrupts_pending_text());
    assert!(!decoder.has_pending());
}

#[test]
fn unknown_escape_resolves_to_ignore_instead_of_escape() {
    let mut decoder = TerminalActionDecoder::default();
    decoder.feed(0x1b, context(1, true));
    let action = decoded(decoder.feed(b'x', context(2, false)));
    assert_eq!(action.action, Action::Ignore);
    assert!(action.cancel_pending);
    assert!(!decoder.has_pending());
}

#[test]
fn unknown_complete_csi_stays_pending_until_its_final_byte_and_resolves_to_ignore() {
    let mut decoder = TerminalActionDecoder::default();
    decoder.feed(0x1b, context(1, true));
    for byte in *b"[>0" {
        let ingress = decoder.feed(byte, context(1, true));
        assert_eq!(ingress.event(), None);
        assert!(decoder.has_pending());
    }
    let action = decoded(decoder.feed(b'q', context(1, true)));
    assert_eq!(action.action, Action::Ignore);
    assert!(action.cancel_pending);
    assert!(!decoder.has_pending());
}

#[test]
fn incomplete_csi_expires_without_producing_escape() {
    let mut decoder = TerminalActionDecoder::default();
    decoder.feed(0x1b, context(1, true));
    decoder.feed(b'[', context(1, true));
    let ingress = decoder.flush(UnixMillis::new(31), 30, false);
    assert_eq!(ingress.event(), None);
    assert!(!decoder.has_pending());
}
