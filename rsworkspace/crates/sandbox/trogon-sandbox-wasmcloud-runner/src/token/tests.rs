use super::*;

#[test]
fn equal_tokens_match() {
    assert!(constant_time_eq(b"secret", b"secret"));
    assert!(constant_time_eq(b"", b""));
}

#[test]
fn any_difference_fails() {
    assert!(!constant_time_eq(b"secret", b"secreT"));
    assert!(!constant_time_eq(b"secret", b"secre"));
    assert!(!constant_time_eq(b"secre", b"secret"));
    assert!(!constant_time_eq(b"ab", b"ab\0"));
    assert!(!constant_time_eq(b"", b"x"));
}

#[test]
fn authorized_needs_both_sides() {
    assert!(authorized(Some(b"t"), Some(b"t")));
    assert!(!authorized(Some(b"t"), Some(b"u")));
    assert!(!authorized(Some(b"t"), None));
    assert!(!authorized(None, Some(b"t")));
    assert!(!authorized(None, None));
}

#[test]
fn an_empty_expected_token_never_authorizes() {
    assert!(!authorized(Some(b""), Some(b"")));
}
