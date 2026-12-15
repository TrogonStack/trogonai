//! The pieces of text this domain carries, each bounded by what it is.

use crate::limits::{MAX_AUTHORITY_TEXT_BYTES, MAX_COMMAND_BYTES, MAX_MATCH_BYTES, MAX_SHELL_PATH_BYTES, bounded_text};
use serde::{Deserialize, Serialize};

/// Text that is empty, too long, or carries a NUL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("that is not text this domain carries")]
pub struct NotBoundedTextError;

/// The name [`NotBoundedTextError`] had before every error type ended in `Error`.
pub type NotBoundedText = NotBoundedTextError;

macro_rules! bounded {
    ($name:ident, $bound:expr, $doc:literal) => {
        #[doc = $doc]
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(source: D) -> Result<Self, D::Error> {
                Self::new(String::deserialize(source)?).map_err(serde::de::Error::custom)
            }
        }

        impl $name {
            /// The longest this may be.
            pub const MAX_BYTES: usize = $bound;

            /// Reads text as this.
            ///
            /// # Errors
            ///
            /// [`NotBoundedTextError`] when it is empty, longer than
            /// [`Self::MAX_BYTES`], or carries a NUL.
            pub fn new(text: impl Into<String>) -> Result<Self, NotBoundedTextError> {
                let text = text.into();
                if bounded_text(&text, Self::MAX_BYTES) {
                    Ok(Self(text))
                } else {
                    Err(NotBoundedTextError)
                }
            }

            /// The text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(&self.0)
            }
        }
    };
}

bounded!(
    AuthorityText,
    MAX_AUTHORITY_TEXT_BYTES,
    "A piece of text carried inside terminal authority: a host, a path, a URL."
);
bounded!(CommandText, MAX_COMMAND_BYTES, "A command to run.");
bounded!(
    MatchPattern,
    MAX_MATCH_BYTES,
    "Something to look for in a terminal's output or on its screen."
);
bounded!(ShellPath, MAX_SHELL_PATH_BYTES, "Where a shell lives.");

/// A path that is not absolute, or is not text this domain carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("that is not an absolute path")]
pub struct NotAbsolutePathError;

/// The name [`NotAbsolutePathError`] had before every error type ended in `Error`.
pub type NotAbsolutePath = NotAbsolutePathError;

/// A path that names one place, wherever it is read from.
///
/// Here that answer is the type: a relative path never reaches the code that would have asked.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct AbsolutePath(String);

impl AbsolutePath {
    /// The longest this may be.
    pub const MAX_BYTES: usize = MAX_AUTHORITY_TEXT_BYTES;

    /// Reads text as an absolute path.
    ///
    /// # Errors
    ///
    /// [`NotAbsolutePathError`] when it is empty, longer than [`Self::MAX_BYTES`],
    /// carries a NUL, or does not begin at the root.
    pub fn new(text: impl Into<String>) -> Result<Self, NotAbsolutePathError> {
        let text = text.into();
        if bounded_text(&text, Self::MAX_BYTES) && text.starts_with('/') {
            Ok(Self(text))
        } else {
            Err(NotAbsolutePathError)
        }
    }

    /// The path.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The path as authority text, which is bounded the same way.
    #[must_use]
    pub fn to_authority_text(&self) -> AuthorityText {
        AuthorityText(self.0.clone())
    }
}

impl std::fmt::Display for AbsolutePath {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for AbsolutePath {
    fn deserialize<D: serde::Deserializer<'de>>(source: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(source)?).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests;
