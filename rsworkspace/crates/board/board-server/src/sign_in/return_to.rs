use percent_encoding::percent_decode_str;

use super::constants::{AUTH_PREFIX, DEFAULT_RETURN_TO, MAX_RETURN_TO_LENGTH};

/// The path with dot segments resolved after percent-decoding, so `/board/%2e%2e/auth/session` reads as `/auth/session`.
fn resolved_path(raw: &str) -> Option<String> {
    let path = raw.split(['?', '#']).next().unwrap_or(raw);
    let decoded = percent_decode_str(path).decode_utf8().ok()?;
    if decoded.contains('\\') {
        return None;
    }
    let mut segments: Vec<&str> = Vec::new();
    for segment in decoded.split('/').skip(1) {
        match segment {
            "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    Some(format!("/{}", segments.join("/")))
}

/// A same-origin path the browser returns to after sign-in. Anything that could leave the origin falls back to Board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReturnTo(String);

impl Default for ReturnTo {
    fn default() -> Self {
        Self(DEFAULT_RETURN_TO.to_owned())
    }
}

impl ReturnTo {
    pub fn parse(raw: &str) -> Option<Self> {
        let mut chars = raw.chars();
        let relative = chars.next() == Some('/') && !matches!(chars.next(), Some('/' | '\\'));
        let plain = !raw.chars().any(|c| c == '\\' || c.is_control() || c.is_whitespace());
        if !(relative && plain && raw.len() <= MAX_RETURN_TO_LENGTH) {
            return None;
        }
        // Sign-in pages are never a destination, however the path spells them.
        let resolved = resolved_path(raw)?;
        (!resolved.starts_with(AUTH_PREFIX) && resolved != AUTH_PREFIX.trim_end_matches('/'))
            .then(|| Self(raw.to_owned()))
    }

    /// Falls back to the Board page for a missing or unsafe value.
    pub fn parse_or_default(raw: Option<&str>) -> Self {
        raw.and_then(Self::parse).unwrap_or_default()
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}
