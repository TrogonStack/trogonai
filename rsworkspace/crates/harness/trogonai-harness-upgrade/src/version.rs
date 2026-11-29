//! What a release calls itself, and which of two releases is the later one.

use std::cmp::Ordering;

mod constants;
pub use constants::MAX_VERSION_BYTES;
use constants::VERSION_PARTS;

/// A version that is not three numbers separated by dots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a version must be three numbers separated by dots")]
pub struct InvalidVersionError;

/// A release version the runtime has checked.
///
/// Held normalized, so `v0.3.62` and `0.3.62` are the same version and a
/// caller comparing two of them does not have to remember which spelling it
/// was handed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// The normalized text, without the leading `v`.
    text: String,
}

impl Version {
    /// The version this text names, or nothing when it does not name one.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidVersionError`] unless the text is three dot-separated runs
    /// of digits, each of which fits in a `u32`, and the whole of it is within
    /// [`MAX_VERSION_BYTES`].
    pub fn parse(raw: &str) -> Result<Self, InvalidVersionError> {
        let normalized = normalize_version(raw);
        if !is_valid_version(normalized) {
            return Err(InvalidVersionError);
        }
        Ok(Self {
            text: normalized.to_owned(),
        })
    }

    /// The version as it is written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The three numbers this version is made of.
    #[must_use]
    pub fn parts(&self) -> [u32; VERSION_PARTS] {
        version_parts(&self.text)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.parts().cmp(&other.parts())
    }
}

/// The same version without the `v` some releases put in front of it.
#[must_use]
pub fn normalize_version(raw: &str) -> &str {
    raw.strip_prefix('v').unwrap_or(raw)
}

/// Whether two versions name the same release.
#[must_use]
pub fn versions_equal(a: &str, b: &str) -> bool {
    normalize_version(a) == normalize_version(b)
}

/// Which of two versions is the later one.
///
/// Deliberately lenient, because one side of every real comparison is the
/// running build's stamp: a part that is missing or is not a number counts as
/// zero rather than refusing to answer, so an unstamped build reads as older
/// than every release instead of blocking the upgrade check entirely.
#[must_use]
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    version_parts(a).cmp(&version_parts(b))
}

/// Whether this text is a version the runtime will act on.
#[must_use]
pub fn is_valid_version(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > MAX_VERSION_BYTES {
        return false;
    }
    let mut count = 0;
    for part in raw.split('.') {
        if count == VERSION_PARTS || part.is_empty() {
            return false;
        }
        if !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return false;
        }
        if part.parse::<u32>().is_err() {
            return false;
        }
        count += 1;
    }
    count == VERSION_PARTS
}

/// The three numbers this text is read as, whatever it actually says.
fn version_parts(raw: &str) -> [u32; VERSION_PARTS] {
    let mut values = [0; VERSION_PARTS];
    let mut parts = normalize_version(raw).split('.');
    for value in &mut values {
        let Some(part) = parts.next() else { break };
        *value = part.parse().unwrap_or(0);
    }
    values
}

#[cfg(test)]
mod tests;
