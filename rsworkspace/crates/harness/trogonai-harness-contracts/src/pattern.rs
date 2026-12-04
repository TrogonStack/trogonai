//! The glob dialect stored permission rules are written in.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// A rule's permission or target pattern.
///
/// `*` matches any run of bytes including none, `?` matches exactly one byte,
/// and a pattern ending in `/**` additionally matches the directory itself and
/// everything under it. Everything else is literal. Matching is byte-wise, not
/// path-aware: the caller supplies an already-normalized target.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GlobPattern(String);

impl GlobPattern {
    /// Wraps a pattern string.
    ///
    /// Every string is a valid pattern, so this cannot fail. The type exists so a
    /// pattern cannot be compared to a target with `==` by accident, which is the
    /// mistake that silently turns a rule into a no-op.
    #[must_use]
    pub fn new(pattern: impl Into<String>) -> Self {
        Self(pattern.into())
    }

    /// The pattern as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this pattern covers `candidate`.
    #[must_use]
    pub fn matches(&self, candidate: &str) -> bool {
        self.matches_directory_tree(candidate) || self.matches_glob(candidate)
    }

    /// Whether this pattern covers every possible target.
    ///
    /// Only a run of `*` qualifies. `/**` does not, because it is anchored at the
    /// root and a target need not be a path.
    #[must_use]
    pub fn is_global(&self) -> bool {
        !self.0.is_empty() && self.0.bytes().all(|byte| byte == b'*')
    }

    fn matches_directory_tree(&self, candidate: &str) -> bool {
        let Some(directory) = self.0.strip_suffix("/**") else {
            return false;
        };
        if directory.is_empty() {
            return candidate.starts_with('/');
        }
        candidate == directory
            || candidate
                .strip_prefix(directory)
                .is_some_and(|rest| rest.starts_with('/'))
    }

    /// Matches `*` and `?` in one left-to-right pass.
    ///
    /// This backtracks to the most recent star instead of exploring every split, which decides
    /// the same language in linear space and quadratic time at worst.
    fn matches_glob(&self, candidate: &str) -> bool {
        let pattern = self.0.as_bytes();
        let candidate = candidate.as_bytes();

        let (mut pattern_at, mut candidate_at) = (0, 0);
        let mut star: Option<(usize, usize)> = None;
        while candidate_at < candidate.len() {
            match pattern.get(pattern_at) {
                Some(b'*') => {
                    star = Some((pattern_at, candidate_at));
                    pattern_at += 1;
                }
                Some(&byte) if byte == b'?' || byte == candidate[candidate_at] => {
                    pattern_at += 1;
                    candidate_at += 1;
                }
                _ => match star {
                    // The last star swallows one more byte and the pattern
                    // resumes just after it.
                    Some((star_at, consumed)) => {
                        pattern_at = star_at + 1;
                        candidate_at = consumed + 1;
                        star = Some((star_at, candidate_at));
                    }
                    None => return false,
                },
            }
        }
        pattern[pattern_at..].iter().all(|byte| *byte == b'*')
    }
}

/// A pattern that covers one directory and everything under it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DirectoryTreePattern {
    root: PathBuf,
}

impl DirectoryTreePattern {
    /// The suffix that makes a pattern cover a whole tree.
    pub const SUFFIX: &'static str = "/**";

    /// The pattern covering everything under `directory`.
    ///
    /// A trailing separator is dropped so `/src` and `/src/` are one pattern
    /// rather than two that never match each other.
    #[must_use]
    pub fn for_directory(directory: impl AsRef<Path>) -> Self {
        let root: PathBuf = directory.as_ref().components().collect();
        Self {
            root: if root.as_os_str().is_empty() {
                PathBuf::from("/")
            } else {
                root
            },
        }
    }

    /// Reads a pattern back as a tree pattern, if that is what it is.
    ///
    /// A bare `/**` names the filesystem root, which is why the empty remainder
    /// becomes `/` rather than an empty path.
    #[must_use]
    pub fn parse(pattern: &GlobPattern) -> Option<Self> {
        let root = pattern.as_str().strip_suffix(Self::SUFFIX)?;
        Some(Self::for_directory(if root.is_empty() { "/" } else { root }))
    }

    /// The directory this covers.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The directory this covers, when it names one directory rather than a
    /// family of them.
    ///
    /// A root containing `*` or `?` is a glob that happens to end in `/**`, and
    /// treating it as a literal path would compare a pattern to a path as if it
    /// were one.
    #[must_use]
    pub fn literal_root(&self) -> Option<&Path> {
        let root = self.root.as_os_str().as_encoded_bytes();
        (!root.iter().any(|byte| *byte == b'*' || *byte == b'?')).then_some(self.root.as_path())
    }

    /// Whether this pattern covers everything `narrower` covers.
    #[must_use]
    pub fn contains(&self, narrower: &Self) -> bool {
        narrower.root.starts_with(&self.root)
    }
}

impl fmt::Display for DirectoryTreePattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.root == Path::new("/") {
            return f.write_str(Self::SUFFIX);
        }
        write!(f, "{}{}", self.root.display(), Self::SUFFIX)
    }
}

impl From<&DirectoryTreePattern> for GlobPattern {
    fn from(pattern: &DirectoryTreePattern) -> Self {
        Self::new(pattern.to_string())
    }
}

impl fmt::Display for GlobPattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for GlobPattern {
    fn from(pattern: &str) -> Self {
        Self::new(pattern)
    }
}

impl From<String> for GlobPattern {
    fn from(pattern: String) -> Self {
        Self(pattern)
    }
}

#[cfg(test)]
mod tests;
