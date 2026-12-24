//! Which commit a build was cut from.

mod constants;
use constants::SHORT_REVISION_CHARS;
pub use constants::{BUILD_REVISION, MAX_REVISION_BYTES, MIN_REVISION_BYTES, UNSTAMPED};

/// A revision that is not a commit hash.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a revision must be a run of hexadecimal characters")]
pub struct InvalidRevisionError;

/// A commit hash the runtime has checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision {
    /// The hash as the manifest wrote it.
    text: String,
}

impl Revision {
    /// The revision this text names, or nothing when it does not name one.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidRevisionError`] unless the text is between
    /// [`MIN_REVISION_BYTES`] and [`MAX_REVISION_BYTES`] hexadecimal
    /// characters. The length floor is what keeps a one-character "revision"
    /// from matching every build there is.
    pub fn parse(raw: &str) -> Result<Self, InvalidRevisionError> {
        if !is_valid_revision(raw) {
            return Err(InvalidRevisionError);
        }
        Ok(Self { text: raw.to_owned() })
    }

    /// The revision as it is written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The much shorter form a person reads.
    #[must_use]
    pub fn short(&self) -> &str {
        let end = self.text.len().min(SHORT_REVISION_CHARS);
        &self.text[..end]
    }

    /// Whether the build stamped with `current` was cut from this revision.
    ///
    /// The comparison runs over as much as the two have in common, because the
    /// running build is usually stamped with a short hash and the manifest
    /// always names the full one. A build with no stamp at all is never the
    /// same build: with nothing to compare, the honest answer is that runtime does
    /// not know, and treating "I do not know" as "already installed" is how a
    /// machine stays on an old build forever.
    #[must_use]
    pub fn matches_build(&self, current: &str) -> bool {
        if current == UNSTAMPED {
            return false;
        }
        let common = self.text.len().min(current.len());
        if common < MIN_REVISION_BYTES {
            return false;
        }
        self.text[..common].eq_ignore_ascii_case(&current[..common])
    }
}

impl std::fmt::Display for Revision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

/// Whether this text is a revision the runtime will act on.
#[must_use]
pub fn is_valid_revision(raw: &str) -> bool {
    if raw.len() < MIN_REVISION_BYTES || raw.len() > MAX_REVISION_BYTES {
        return false;
    }
    raw.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests;
