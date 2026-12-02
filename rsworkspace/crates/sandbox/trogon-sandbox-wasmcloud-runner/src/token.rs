use std::hint::black_box;

/// Compares two tokens without stopping at the first difference. Runs over the
/// longer input, and a length mismatch fails even when the shorter one is a
/// zero-padded prefix of the other.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let longest = a.len().max(b.len());
    let mut diff = a.len() ^ b.len();
    for i in 0..longest {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(x ^ y);
    }
    black_box(diff) == 0
}

/// A request is authorized only when a nonempty expected token is configured
/// and the request carries an identical one.
pub fn authorized(expected: Option<&[u8]>, provided: Option<&[u8]>) -> bool {
    match (expected, provided) {
        (Some(e), Some(p)) if !e.is_empty() => constant_time_eq(e, p),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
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
}
