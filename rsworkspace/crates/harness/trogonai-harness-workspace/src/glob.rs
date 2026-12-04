//! Matching workspace paths against a glob.

use std::fmt;

mod constants;
pub use constants::MAX_PATTERN_BYTES;

/// Why a glob could not be compiled.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GlobError {
    /// The pattern is longer than [`MAX_PATTERN_BYTES`].
    #[error("a glob is at most {MAX_PATTERN_BYTES} bytes, and this one is {0}")]
    PatternTooLong(usize),
}

/// A compiled glob over workspace paths.
///
/// A pattern with no `/` is matched against the basename alone, so `*.rs` finds
/// a file at any depth. One with a `/` is matched segment by segment against the
/// whole path, so `src/*.rs` does not reach `src/core/main.rs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathGlob {
    raw: String,
    segments: Vec<String>,
}

impl PathGlob {
    /// Compiles a glob.
    ///
    /// # Errors
    ///
    /// Returns [`GlobError::PatternTooLong`] for a pattern past the byte limit.
    pub fn compile(raw: impl Into<String>) -> Result<Self, GlobError> {
        let raw = raw.into();
        if raw.len() > MAX_PATTERN_BYTES {
            return Err(GlobError::PatternTooLong(raw.len()));
        }
        let segments = if raw.contains('/') {
            segments_of(&raw).map(str::to_owned).collect()
        } else {
            Vec::new()
        };
        Ok(Self { raw, segments })
    }

    /// The pattern as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// Whether the pattern spans directories rather than naming a file.
    #[must_use]
    pub fn is_segmented(&self) -> bool {
        !self.segments.is_empty()
    }

    /// Whether the pattern matches a path.
    #[must_use]
    pub fn matches_path(&self, candidate: &str) -> bool {
        if self.segments.is_empty() {
            return matches_segment(&self.raw, basename(candidate));
        }
        self.matches_segments(candidate)
    }

    /// Whether a pattern naming no directory matches a bare file name.
    ///
    /// A segmented pattern never matches a basename, because the directories it
    /// names are the point of it.
    #[must_use]
    pub fn matches_basename(&self, basename: &str) -> bool {
        if !self.segments.is_empty() {
            return false;
        }
        matches_segment(&self.raw, basename)
    }

    /// Walks the candidate's segments once, carrying which prefixes of the
    /// pattern are still live.
    ///
    /// One pass over the candidate rather than a search over the ways `**`
    /// could be split, so a pattern dense with globstars costs no more than a
    /// pattern without one.
    fn matches_segments(&self, candidate: &str) -> bool {
        let width = self.segments.len() + 1;
        let mut reached = vec![false; width];
        reached[0] = true;
        for (index, segment) in self.segments.iter().enumerate() {
            reached[index + 1] = reached[index] && segment == "**";
        }

        let mut next = vec![false; width];
        for candidate_segment in segments_of(candidate) {
            next.iter_mut().for_each(|live| *live = false);
            for (index, segment) in self.segments.iter().enumerate() {
                next[index + 1] = if segment == "**" {
                    // A globstar stands for zero or more segments, so it stays
                    // live once entered and can also be skipped over entirely.
                    next[index] || reached[index + 1]
                } else {
                    reached[index] && matches_segment(segment, candidate_segment)
                };
            }
            reached.copy_from_slice(&next);
        }

        reached[self.segments.len()]
    }
}

impl fmt::Display for PathGlob {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.raw)
    }
}

/// Splits on `/`, dropping only the empty segment a trailing separator leaves.
///
/// An empty path has no segments at all, which is what lets `**` match it. An
/// interior empty segment is kept, so `a//b` is three segments and not two: a
/// pattern and a path are split by the same rule, and collapsing the run on one
/// side alone would make them disagree about what they are naming.
fn segments_of(path: &str) -> impl Iterator<Item = &str> {
    let count = if path.is_empty() {
        0
    } else {
        let parts = path.split('/').count();
        if path.ends_with('/') { parts - 1 } else { parts }
    };
    path.split('/').take(count)
}

/// The last component of a path, with any trailing separators ignored.
fn basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(slash) => &trimmed[slash + 1..],
        None => trimmed,
    }
}

/// Matches one pattern segment against one path segment.
///
/// `*` stands for any run of characters within the segment and `?` for exactly
/// one. Backtracking returns to the most recent `*` rather than exploring every
/// way to split the candidate, so an adversarial pattern is linear rather than
/// exponential.
fn matches_segment(pattern: &str, candidate: &str) -> bool {
    let pattern = pattern.as_bytes();
    let candidate = candidate.as_bytes();
    let mut pattern_index = 0;
    let mut candidate_index = 0;
    let mut star: Option<(usize, usize)> = None;

    while candidate_index < candidate.len() {
        if pattern_index < pattern.len() {
            let token = pattern[pattern_index];
            if token == b'*' {
                while pattern_index < pattern.len() && pattern[pattern_index] == b'*' {
                    pattern_index += 1;
                }
                if pattern_index == pattern.len() {
                    return true;
                }
                star = Some((pattern_index, candidate_index));
                continue;
            }
            if token == b'?' || token == candidate[candidate_index] {
                if candidate[candidate_index] == b'/' {
                    return false;
                }
                pattern_index += 1;
                candidate_index += 1;
                continue;
            }
        }

        let Some((retry_pattern, retry_candidate)) = star else {
            return false;
        };
        star = Some((retry_pattern, retry_candidate + 1));
        candidate_index = retry_candidate + 1;
        pattern_index = retry_pattern;
    }

    pattern[pattern_index..].iter().all(|token| *token == b'*')
}

#[cfg(test)]
mod tests;
