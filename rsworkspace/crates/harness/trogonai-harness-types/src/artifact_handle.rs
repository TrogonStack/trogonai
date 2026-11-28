//! Naming a file on disk after the bytes it holds.

pub use crate::constants::DIGEST_HEX_LEN;
use core::fmt;

use crate::ContentHash;

/// Text that is not a handle with the expected suffix.
#[derive(thiserror::Error, Debug, Clone, Copy, PartialEq, Eq)]
#[error("an artifact handle must end with its suffix")]
pub struct InvalidArtifactHandleError;

/// The name of one session sidecar file, split at its suffix.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ArtifactHandle {
    text: String,
    suffix_len: usize,
}

impl ArtifactHandle {
    /// A handle, if the text ends with the suffix it is supposed to have.
    pub fn new(text: impl Into<String>, suffix: &str) -> Result<Self, InvalidArtifactHandleError> {
        let text = text.into();
        if suffix.is_empty() || !text.ends_with(suffix) {
            return Err(InvalidArtifactHandleError);
        }
        Ok(Self {
            text,
            suffix_len: suffix.len(),
        })
    }

    /// The whole name, as it appears on disk.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The name without its suffix.
    #[must_use]
    pub fn stem(&self) -> &str {
        &self.text[..self.text.len() - self.suffix_len]
    }

    /// The suffix.
    #[must_use]
    pub fn suffix(&self) -> &str {
        &self.text[self.text.len() - self.suffix_len..]
    }

    /// The same handle with the digest of its contents appended to the stem.
    #[must_use]
    pub fn content_addressed(&self, digest: &ContentHash) -> Self {
        let mut text = String::with_capacity(self.text.len() + DIGEST_HEX_LEN + 1);
        text.push_str(self.stem());
        text.push('-');
        text.push_str(&digest_prefix_hex(digest));
        text.push_str(self.suffix());
        Self {
            text,
            suffix_len: self.suffix_len,
        }
    }

    /// The digest this handle carries, when it carries one at all.
    #[must_use]
    pub fn digest_hex(&self) -> Option<&str> {
        let stem = self.stem();
        let separator = stem.rfind('-')?;
        let encoded = &stem[separator + 1..];
        if encoded.len() != DIGEST_HEX_LEN {
            return None;
        }
        if !encoded
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return None;
        }
        Some(encoded)
    }

    /// Whether this handle names exactly the bytes that hash to this digest.
    #[must_use]
    pub fn matches_digest(&self, digest: &ContentHash) -> bool {
        self.digest_hex() == Some(digest_prefix_hex(digest).as_str())
    }
}

fn digest_prefix_hex(digest: &ContentHash) -> String {
    crate::hex::encode(&digest.as_bytes()[..DIGEST_HEX_LEN / 2])
}

impl fmt::Display for ArtifactHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.text)
    }
}

#[cfg(test)]
mod tests;
