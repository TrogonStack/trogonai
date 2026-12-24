use super::{MAX_INPUT_BYTES, RetainError, Runtime};

#[test]
fn native_clear_probe_retains_input_until_it_settles() {
    let mut runtime = Runtime::default();

    runtime.begin(17, b'a');
    runtime.retain_bytes(b"bc").expect("input fits");

    assert!(runtime.active());
    assert_eq!(runtime.expected_row(), 17);
    assert_eq!(runtime.retained_input(), b"abc");

    let retained = runtime.settle();
    assert_eq!(retained, b"abc");
    assert!(!runtime.active());
}

#[test]
fn native_clear_probe_bounds_held_input() {
    let mut runtime = Runtime::default();

    runtime.begin(17, b'a');
    let fill = vec![b'b'; MAX_INPUT_BYTES - 1];
    runtime.retain_bytes(&fill).expect("input fits");

    assert!(!runtime.can_retain_bytes(1));
    assert_eq!(runtime.retain_bytes(b"c"), Err(RetainError::InputOverflow));
    assert_eq!(runtime.retained_input().len(), MAX_INPUT_BYTES);
    assert_eq!(runtime.retained_input().last(), Some(&b'b'));
}

#[test]
fn native_clear_probe_records_disabled_late_response_window() {
    let mut runtime = Runtime::default();

    assert!(!runtime.disabled());
    assert!(!runtime.awaiting_late_response());

    runtime.disable(true);
    assert!(runtime.disabled());
    assert!(runtime.awaiting_late_response());

    runtime.finish_late_response();
    assert!(!runtime.awaiting_late_response());
}

#[test]
fn native_clear_probe_clears_settled_input_before_restarting() {
    let mut runtime = Runtime::default();

    runtime.begin(17, b'a');
    runtime.retain_bytes(b"bc").expect("input fits");
    assert_eq!(runtime.settle(), b"abc");
    runtime.clear_settled_input();

    runtime.begin(23, b'z');
    assert_eq!(runtime.expected_row(), 23);
    assert_eq!(runtime.retained_input(), b"z");
}

#[test]
fn native_clear_probe_begin_clears_late_response_but_preserves_disabled_state() {
    let mut runtime = Runtime::default();

    runtime.disable(true);
    assert!(runtime.disabled());
    assert!(runtime.awaiting_late_response());

    runtime.begin(17, b'a');
    assert!(runtime.disabled());
    assert!(!runtime.awaiting_late_response());
}

#[test]
fn native_clear_probe_without_an_active_probe_expects_no_reported_row() {
    let runtime = Runtime::default();

    assert!(!runtime.active());
    assert_eq!(runtime.expected_row(), 0);
}
