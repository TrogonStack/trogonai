//! The header a configured provider reads a conversation's id from.

use std::fmt;

mod constants;
use constants::{MAX_HEADER_BYTES, OWNED_HEADERS};

/// A lowercase HTTP header name that carries the conversation id on each turn.
///
/// Routers use it to keep one conversation on one upstream and to reuse its
/// prompt cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionHeader(String);

/// Why a session header name was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidSessionHeaderError {
    /// The name is empty, too long, or holds a byte outside lowercase letters,
    /// digits and `-`.
    #[error("session header must be a lowercase header name")]
    Malformed,
    /// The name is one the runtime already sends.
    #[error("session header names a header the runtime already sends")]
    Owned,
}

/// The name this type had before it carried the `Error` suffix.
pub type InvalidSessionHeader = InvalidSessionHeaderError;

impl SessionHeader {
    /// Accepts a lowercase header name the runtime does not already send.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidSessionHeaderError::Malformed`] for anything but lowercase
    /// letters, digits and inner `-`, and [`InvalidSessionHeaderError::Owned`] for a
    /// header the request already carries.
    pub fn new(raw: &str) -> Result<Self, InvalidSessionHeaderError> {
        let shaped = !raw.is_empty()
            && raw.len() <= MAX_HEADER_BYTES
            && !raw.starts_with('-')
            && !raw.ends_with('-')
            && raw
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
        if !shaped {
            return Err(InvalidSessionHeaderError::Malformed);
        }
        if OWNED_HEADERS.contains(&raw) || raw.starts_with("anthropic-") {
            return Err(InvalidSessionHeaderError::Owned);
        }
        Ok(Self(raw.to_owned()))
    }

    /// The header name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SessionHeader {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests;
