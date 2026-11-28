//! URL redaction for anything a person or a log will read.

use std::fmt;

use crate::into_text;

const PLACEHOLDER: &[u8] = b"[redacted]";

/// A URL with its credentials removed, safe to show or log.
///
/// Its only constructor redacts, so nothing typed as a display URL still carries
/// a signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayUrl(String);

impl DisplayUrl {
    /// Redacts userinfo and credential-like query values.
    ///
    /// Userinfo ends at the last `@`. Query values are bounded by their segment and fragment
    /// boundaries; `://` inside a path cannot become a scheme separator.
    #[must_use]
    pub fn redacted(raw: &str) -> Self {
        let bytes = raw.as_bytes();
        let mut out: Vec<u8> = Vec::with_capacity(raw.len());

        let scheme_end = scheme_separator(bytes);
        let mut query_search_start = 0;
        if let Some(end) = scheme_end {
            let authority_start = end + b"://".len();
            let authority_end = first_delimiter(bytes, authority_start, b"/?#");
            match rfind_byte(&bytes[authority_start..authority_end], b'@') {
                Some(at) => {
                    out.extend_from_slice(&bytes[..authority_start]);
                    out.extend_from_slice(PLACEHOLDER);
                    out.push(b'@');
                    out.extend_from_slice(&bytes[authority_start + at + 1..authority_end]);
                }
                None => out.extend_from_slice(&bytes[..authority_end]),
            }
            query_search_start = authority_end;
        }

        let Some(query_marker) = find_byte_from(bytes, query_search_start, b'?') else {
            out.extend_from_slice(&bytes[query_search_start..]);
            return Self(into_text(out));
        };
        out.extend_from_slice(&bytes[query_search_start..query_marker + 1]);

        let query_end = find_byte_from(bytes, query_marker + 1, b'#').unwrap_or(bytes.len());
        let query = &bytes[query_marker + 1..query_end];
        let mut offset = 0;
        while offset < query.len() {
            let segment_end = find_byte(&query[offset..], b'&').map_or(query.len(), |at| at + offset);
            match find_byte(&query[offset..segment_end], b'=').map(|at| at + offset) {
                Some(equals) => {
                    out.extend_from_slice(&query[offset..equals]);
                    out.push(b'=');
                    if sensitive_query_key(&query[offset..equals]) {
                        out.extend_from_slice(PLACEHOLDER);
                    } else {
                        out.extend_from_slice(&query[equals + 1..segment_end]);
                    }
                }
                None => out.extend_from_slice(&query[offset..segment_end]),
            }
            if segment_end < query.len() {
                out.push(b'&');
            }
            offset = segment_end + 1;
        }
        out.extend_from_slice(&bytes[query_end..]);
        Self(into_text(out))
    }

    /// The redacted URL.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The redacted URL, owned.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for DisplayUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Whether a query key names a credential.
///
/// Compared after percent-decoding, because `X-Amz-%43redential` is the same key
/// as `X-Amz-Credential` to every server and a different string to a naive match.
fn sensitive_query_key(key: &[u8]) -> bool {
    if percent_decoded_eq_ignore_case(key, b"sig") {
        return true;
    }
    const NEEDLES: [&str; 12] = [
        "password",
        "passwd",
        "token",
        "api_key",
        "r-key01",
        "secret",
        "authorization",
        "cookie",
        "signature",
        "credential",
        "access_key",
        "private_key",
    ];
    NEEDLES
        .iter()
        .any(|needle| percent_decoded_contains_ignore_case(key, needle.as_bytes()))
}

fn percent_decoded_eq_ignore_case(text: &[u8], expected: &[u8]) -> bool {
    let mut index = 0;
    for &wanted in expected {
        match next_percent_decoded_byte(text, &mut index) {
            Some(byte) if byte.eq_ignore_ascii_case(&wanted) => {}
            _ => return false,
        }
    }
    index == text.len()
}

fn percent_decoded_contains_ignore_case(text: &[u8], needle: &[u8]) -> bool {
    for start in 0..text.len() {
        let mut index = start;
        let matched = needle.iter().all(|&wanted| {
            matches!(
                next_percent_decoded_byte(text, &mut index),
                Some(byte) if byte.eq_ignore_ascii_case(&wanted)
            )
        });
        if matched {
            return true;
        }
    }
    false
}

fn next_percent_decoded_byte(text: &[u8], index: &mut usize) -> Option<u8> {
    let at = *index;
    if at >= text.len() {
        return None;
    }
    if text[at] == b'%'
        && at + 2 < text.len()
        && let Some(high) = hex_value(text[at + 1])
        && let Some(low) = hex_value(text[at + 2])
    {
        *index = at + 3;
        return Some(high * 16 + low);
    }
    *index = at + 1;
    Some(text[at])
}

fn hex_value(byte: u8) -> Option<u8> {
    char::from(byte).to_digit(16).and_then(|digit| u8::try_from(digit).ok())
}

/// The `://` that separates a scheme from an authority, when there is one.
///
/// A bare path whose query happens to carry a URL, as in `/go?to=https://x`, has
/// a `://` in it and no scheme of its own. Accepting it as a scheme makes the
/// authority walk run over the wrong bytes and leaves the real query
/// unredacted. A scheme's separator comes before every `/`, `?` and `#` in the
/// URL, so that is the test.
fn scheme_separator(text: &[u8]) -> Option<usize> {
    find_slice(text, b"://").filter(|at| *at < first_delimiter(text, 0, b"/?#"))
}

fn find_slice(text: &[u8], needle: &[u8]) -> Option<usize> {
    text.windows(needle.len()).position(|window| window == needle)
}

fn find_byte(text: &[u8], needle: u8) -> Option<usize> {
    text.iter().position(|byte| *byte == needle)
}

fn rfind_byte(text: &[u8], needle: u8) -> Option<usize> {
    text.iter().rposition(|byte| *byte == needle)
}

fn find_byte_from(text: &[u8], start: usize, needle: u8) -> Option<usize> {
    find_byte(&text[start..], needle).map(|offset| offset + start)
}

fn first_delimiter(text: &[u8], start: usize, delimiters: &[u8]) -> usize {
    text[start..]
        .iter()
        .position(|byte| delimiters.contains(byte))
        .map_or(text.len(), |offset| offset + start)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redacted(raw: &str) -> String {
        DisplayUrl::redacted(raw).into_string()
    }

    #[test]
    fn userinfo_and_credential_query_values_are_masked() {
        assert_eq!(
            redacted(
                "https://user:pass@example.com/docs?safe=ok&token=abc123&X-Amz-%43redential=credential-value&X-Amz-Signature=signature-value"
            ),
            "https://[redacted]@example.com/docs?safe=ok&token=[redacted]&X-Amz-%43redential=[redacted]&X-Amz-Signature=[redacted]"
        );
    }

    #[test]
    fn a_benign_key_containing_sig_survives() {
        assert_eq!(
            redacted("https://example.com/docs?design=blue&sig=secret"),
            "https://example.com/docs?design=blue&sig=[redacted]"
        );
    }

    #[test]
    fn a_url_without_a_query_is_unchanged() {
        assert_eq!(
            redacted("https://example.com/docs/page"),
            "https://example.com/docs/page"
        );
    }

    #[test]
    fn a_fragment_survives_the_query_walk() {
        assert_eq!(
            redacted("https://example.com/p?token=abc#section"),
            "https://example.com/p?token=[redacted]#section"
        );
    }

    #[test]
    fn a_bare_path_with_a_query_is_still_redacted() {
        assert_eq!(redacted("/api?api_key=abc&page=2"), "/api?api_key=[redacted]&page=2");
    }

    #[test]
    fn a_valueless_key_is_left_as_is() {
        assert_eq!(
            redacted("https://example.com/p?token&x=1"),
            "https://example.com/p?token&x=1"
        );
    }

    #[test]
    fn a_scheme_inside_a_path_does_not_disable_query_redaction() {
        assert_eq!(
            redacted("/redirect?to=https://x&token=secret"),
            "/redirect?to=https://x&token=[redacted]"
        );
    }

    #[test]
    fn a_fragment_does_not_bleed_into_a_query_value() {
        assert_eq!(
            redacted("https://example.com/p?a=1#x&y=2"),
            "https://example.com/p?a=1#x&y=2"
        );
    }

    #[test]
    fn the_last_at_ends_the_userinfo() {
        assert_eq!(
            redacted("https://user:p@ss@example.com/x"),
            "https://[redacted]@example.com/x"
        );
    }

    #[test]
    fn a_host_only_authority_is_untouched() {
        assert_eq!(
            redacted("postgres://db.internal:5432/app"),
            "postgres://db.internal:5432/app"
        );
    }
}
