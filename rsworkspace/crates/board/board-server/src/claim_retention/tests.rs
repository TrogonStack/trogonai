use super::*;

#[test]
fn unset_window_disables_the_job() {
    assert_eq!(window(Err(VarError::NotPresent)).unwrap(), None);
}

#[test]
fn window_is_read_in_seconds() {
    assert_eq!(window(Ok(" 86400 ".into())).unwrap(), Some(Duration::from_secs(86_400)));
}

#[test]
fn zero_or_malformed_window_is_rejected() {
    assert!(window(Ok("0".into())).is_err());
    assert!(window(Ok("1d".into())).is_err());
}
