//! The digest a downloaded build has to match before it is installed.
//!
//! The published checksum arrives as a `sha256sum` line, which is the digest
//! followed by the file it describes. Only the digest matters here, and only a
//! full one: a truncated digest that compared equal would be a check that
//! passed without checking.

use std::fmt;

mod constants;
use constants::DIGEST_HEX_LEN;
pub use constants::MAX_CHECKSUM_BYTES;

/// A published SHA-256 digest, as the text it was published as.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Checksum(String);

impl Checksum {
    /// The digest a checksum document names, if it names a whole one.
    ///
    /// The digest is the first field of the first line; a document with no
    /// space in it is taken as a bare digest.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim_matches([' ', '\t', '\r', '\n']);
        let candidate = match trimmed.find(' ') {
            Some(space) => &trimmed[..space],
            None => trimmed.get(..DIGEST_HEX_LEN)?,
        };
        if candidate.len() != DIGEST_HEX_LEN || !candidate.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        Some(Self(candidate.to_owned()))
    }

    /// The digest as published.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `digest` is the digest this names.
    #[must_use]
    pub fn matches(&self, digest: &[u8; 32]) -> bool {
        self.0 == trogonai_harness_types::hex::encode(digest)
    }
}

impl fmt::Display for Checksum {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests;
