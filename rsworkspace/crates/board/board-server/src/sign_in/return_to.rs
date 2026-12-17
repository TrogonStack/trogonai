use super::constants::{DEFAULT_RETURN_TO, MAX_RETURN_TO_LENGTH};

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
        (relative && plain && raw.len() <= MAX_RETURN_TO_LENGTH && !raw.starts_with("/auth/"))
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
