use super::refresh_due;

#[test]
fn a_waiting_call_writes_at_once_and_then_every_ten_seconds() {
    assert!(refresh_due(None, 5));
    assert!(!refresh_due(Some(1_000), 1_250));
    assert!(!refresh_due(Some(1_000), 10_999));
    assert!(refresh_due(Some(1_000), 11_000));
}
