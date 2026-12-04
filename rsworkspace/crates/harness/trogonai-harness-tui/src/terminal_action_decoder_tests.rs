use trogonai_harness_agent::terminal_input::{TerminalInputEvent, TerminalInputIngress};
use trogonai_harness_input::{Action, TerminalDecodeContext};
use trogonai_harness_types::UnixMillis;

use crate::terminal_action_decoder::TerminalActionDecoder;

fn context(now: i64) -> TerminalDecodeContext {
    TerminalDecodeContext {
        now: UnixMillis::new(now),
        paste_active: false,
        cancel_pending: true,
        question_freeform_selected: false,
    }
}

fn feed_pending(decoder: &mut TerminalActionDecoder, bytes: &[u8], now: i64) {
    for &byte in bytes {
        assert_eq!(decoder.feed(byte, context(now)).event(), None);
    }
    assert!(decoder.has_pending());
}

fn assert_action(ingress: TerminalInputIngress, action: Action, cancel_pending: bool) {
    let Some(TerminalInputEvent::Action(decoded)) = ingress.event() else {
        panic!("expected decoded action, got {:?}", ingress.event());
    };
    assert_eq!(decoded.action, action);
    assert_eq!(decoded.cancel_pending, cancel_pending);
}

#[test]
fn mouse_timeout_floor_does_not_delay_a_bare_escape() {
    let mut decoder = TerminalActionDecoder::default();
    feed_pending(&mut decoder, b"\x1b", 0);
    assert_eq!(
        decoder.flush(UnixMillis::new(24), 25, false),
        TerminalInputIngress::default()
    );
    assert_action(decoder.flush(UnixMillis::new(25), 25, false), Action::Escape, true);
    assert!(!decoder.has_pending());
}

#[test]
fn expired_sgr_payload_discards_its_tail_without_cancelling() {
    let mut decoder = TerminalActionDecoder::default();
    feed_pending(&mut decoder, b"\x1b[<64;79", 0);
    assert_eq!(
        decoder.flush(UnixMillis::new(249), 25, false),
        TerminalInputIngress::default()
    );
    assert!(decoder.has_pending());
    assert_eq!(
        decoder.flush(UnixMillis::new(250), 25, false),
        TerminalInputIngress::default()
    );
    assert!(decoder.has_pending());
    for &byte in b";12M" {
        assert_eq!(decoder.feed(byte, context(250)).event(), None);
    }
    assert!(!decoder.has_pending());
    let Some(TerminalInputEvent::Raw(raw)) = decoder.feed(b'x', context(251)).event() else {
        panic!("completed mouse discard must release ordinary input");
    };
    assert_eq!(raw.byte, b'x');
}

#[test]
fn expired_x10_payload_discards_exactly_the_remaining_three_bytes() {
    let mut decoder = TerminalActionDecoder::default();
    feed_pending(&mut decoder, b"\x1b[M", 0);
    assert_eq!(
        decoder.flush(UnixMillis::new(250), 25, false),
        TerminalInputIngress::default()
    );
    for (index, byte) in [0x60, 0x2a, 0x25].into_iter().enumerate() {
        assert_eq!(decoder.feed(byte, context(250)).event(), None);
        assert_eq!(decoder.has_pending(), index < 2);
    }
}

#[test]
fn private_csi_quiet_expiry_does_not_emit_escape() {
    let mut decoder = TerminalActionDecoder::default();
    feed_pending(&mut decoder, b"\x1b[?12", 0);
    assert_eq!(
        decoder.flush(UnixMillis::new(25), 25, false),
        TerminalInputIngress::default()
    );
    assert!(!decoder.has_pending());
}

#[test]
fn mouse_discard_quiet_expiry_uses_the_ordinary_timeout() {
    let mut decoder = TerminalActionDecoder::default();
    feed_pending(&mut decoder, b"\x1b[<", 0);
    assert_eq!(
        decoder.flush(UnixMillis::new(250), 25, false),
        TerminalInputIngress::default()
    );
    assert!(decoder.has_pending());
    assert_eq!(
        decoder.flush(UnixMillis::new(275), 25, false),
        TerminalInputIngress::default()
    );
    assert!(!decoder.has_pending());
}

#[test]
fn escape_restarts_expired_mouse_discard_with_new_cancellation_state() {
    let mut decoder = TerminalActionDecoder::default();
    feed_pending(&mut decoder, b"\x1b[<64", 0);
    assert_eq!(
        decoder.flush(UnixMillis::new(250), 25, false),
        TerminalInputIngress::default()
    );
    feed_pending(&mut decoder, b"\x1b[", 300);
    assert_action(decoder.feed(b'B', context(300)), Action::CursorDown, true);
    assert!(!decoder.has_pending());
}

#[test]
fn meta_prefixed_escape_is_not_a_bare_escape_replay() {
    let mut decoder = TerminalActionDecoder::default();
    feed_pending(&mut decoder, b"\x1b\x1b", 0);
    let ingress = decoder.feed(0x1b, context(1));
    assert_eq!(ingress.event(), None);
    assert_eq!(ingress.replay_byte_after_routing(), None);
    assert!(decoder.has_pending());
}

#[test]
fn paste_active_flush_discards_only_after_the_escape_timeout() {
    let mut decoder = TerminalActionDecoder::default();
    feed_pending(&mut decoder, b"\x1b", 0);
    assert_eq!(
        decoder.flush(UnixMillis::new(24), 25, true),
        TerminalInputIngress::default()
    );
    assert!(decoder.has_pending());
    assert_eq!(
        decoder.flush(UnixMillis::new(25), 25, true),
        TerminalInputIngress::default()
    );
    assert!(!decoder.has_pending());
}

#[test]
fn timeout_comparison_handles_the_full_timestamp_range_in_both_directions() {
    let mut decoder = TerminalActionDecoder::default();
    feed_pending(&mut decoder, b"\x1b", i64::MIN);
    assert_action(
        decoder.flush(UnixMillis::new(i64::MAX), 30, false),
        Action::Escape,
        true,
    );
    feed_pending(&mut decoder, b"\x1b", i64::MAX);
    assert_eq!(
        decoder.flush(UnixMillis::new(i64::MIN), 30, false),
        TerminalInputIngress::default()
    );
    assert!(decoder.has_pending());
}
