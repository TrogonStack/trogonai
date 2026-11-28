//! ASCII byte classification for text at the model boundary.

/// Whether `haystack` contains `needle`, ignoring ASCII case.
///
/// An empty needle is contained in everything, including the empty string.
#[must_use]
pub fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    contains_ignore_case_bytes(haystack.as_bytes(), needle.as_bytes())
}

pub(crate) fn contains_ignore_case_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

/// This is `std.ascii.isWhitespace`, which includes the vertical tab that Rust's own
/// `is_ascii_whitespace` leaves out.
#[must_use]
pub const fn is_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

pub(crate) const fn is_token_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')
}

pub(crate) const fn is_assignment_key_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_needle_matches_and_an_oversized_one_does_not() {
        assert!(contains_ignore_case("Haystack", ""));
        assert!(!contains_ignore_case("short", "longer needle"));
        assert!(contains_ignore_case("Local Coding Assistant", "coding"));
    }

    #[test]
    fn vertical_tab_ends_a_word() {
        assert!(is_whitespace(0x0b), "Zig counts it, so this must too");
        assert!(!0x0b_u8.is_ascii_whitespace(), "and Rust does not");
    }
}
