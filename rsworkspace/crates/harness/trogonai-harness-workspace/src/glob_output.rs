//! What `glob_files` decides once it has candidates, and the text it answers
//! with.
//!
//! The `glob_files` component runs this code: the split of a pattern into the
//! directory to walk and the part that still globs, the match against a single
//! file, and the `[glob]` output.

use std::fmt::Write as _;

use crate::discovery_budget::{DiscoveryCoverage, DiscoveryGap};

mod constants;
use constants::WRITE_CANNOT_FAIL;

/// The fixed prefix of a pattern, split off from the part that still globs.
///
/// Splitting is what keeps `src/**/*.rs` from walking the whole workspace:
/// everything before the first wildcard names a directory, so the walk can
/// start there and the pattern only has to match what is under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaticBase<'a> {
    /// The directory, relative to the search root, the walk starts in. Empty
    /// when the pattern starts with a wildcard or has no directory part.
    pub base: &'a str,
    /// What is matched against paths below `base`.
    pub pattern: &'a str,
}

/// Splits `pattern` into the directory to walk and the part that still globs.
#[must_use]
pub fn split_static_base(pattern: &str) -> StaticBase<'_> {
    let Some(first_glob) = first_glob_char(pattern) else {
        let Some(dirname) = dirname_posix(pattern) else {
            return StaticBase { base: "", pattern };
        };
        return StaticBase {
            base: dirname,
            pattern: basename_posix(pattern),
        };
    };
    let static_prefix = &pattern[..first_glob];
    let Some(last_sep) = last_path_separator(static_prefix) else {
        return StaticBase { base: "", pattern };
    };
    if last_sep == 0 && is_path_separator(static_prefix.as_bytes()[0]) {
        return StaticBase {
            base: &static_prefix[..1],
            pattern: &pattern[1..],
        };
    }
    StaticBase {
        base: &static_prefix[..last_sep],
        pattern: &pattern[last_sep + 1..],
    }
}

fn first_glob_char(pattern: &str) -> Option<usize> {
    pattern
        .bytes()
        .position(|byte| matches!(byte, b'*' | b'?' | b'[' | b'{'))
}

fn last_path_separator(path: &str) -> Option<usize> {
    path.bytes().rposition(is_path_separator)
}

fn is_path_separator(byte: u8) -> bool {
    byte == b'/' || byte == b'\\'
}

/// Written out rather than taken from [`std::path::Path::parent`], which
/// answers `Some("")` where this answers `None`, and the two are different
/// calls: `None` is what makes a bare `README.md` search the requested root
/// instead of the filesystem root.
fn dirname_posix(path: &str) -> Option<&str> {
    let bytes = path.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut end = bytes.len() - 1;
    while bytes[end] == b'/' {
        if end == 0 {
            return None;
        }
        end -= 1;
    }
    while bytes[end] != b'/' {
        if end == 0 {
            return None;
        }
        end -= 1;
    }
    if end == 0 {
        return if bytes[0] == b'/' { Some(&path[..1]) } else { None };
    }
    Some(&path[..end])
}

/// The last component of a `/`-separated path, as `std.fs.path.basename`
/// reads it on POSIX.
///
/// A search root that is a file is matched by this name alone.
#[must_use]
pub fn basename_posix(path: &str) -> &str {
    let bytes = path.as_bytes();
    if bytes.is_empty() {
        return "";
    }
    let mut end = bytes.len() - 1;
    while bytes[end] == b'/' {
        if end == 0 {
            return "";
        }
        end -= 1;
    }
    let mut start = end;
    end += 1;
    while bytes[start] != b'/' {
        if start == 0 {
            return &path[..end];
        }
        start -= 1;
    }
    &path[start + 1..end]
}

/// `child` named below `root`, which is `.` or empty for the search root
/// itself.
#[must_use]
pub fn join_relative(root: &str, child: &str) -> String {
    if root.is_empty() || root == "." {
        return child.to_owned();
    }
    format!("{root}/{child}")
}

/// What a listing says about the candidate set it was drawn from.
///
/// A truncated candidate set answers a question narrower than the one asked,
/// and a caller told only the matches cannot tell the difference between
/// "these are all of them" and "these are all I looked at".
#[derive(Debug, Clone, Copy)]
pub struct CandidateNotes {
    /// What discovery could not see.
    pub coverage: DiscoveryCoverage,
    /// The candidate cap discovery ran under.
    pub candidate_cap: usize,
    /// Candidates left out because their path was too long to carry.
    pub skipped_overlong: usize,
}

impl CandidateNotes {
    /// Notes for a candidate set that is complete.
    #[must_use]
    pub fn none() -> Self {
        Self {
            coverage: DiscoveryCoverage::default(),
            candidate_cap: crate::discovery::DEFAULT_CANDIDATE_CAP,
            skipped_overlong: 0,
        }
    }

    /// Writes one line per gap, or nothing for a complete candidate set.
    pub fn write(&self, out: &mut String) {
        for (gap, reason) in [
            (
                DiscoveryGap::DirectoryEntryLimit,
                "per-directory acquisition limit reached",
            ),
            (DiscoveryGap::AcquisitionBudget, "aggregate acquisition budget reached"),
            (DiscoveryGap::UnreadableDirectory, "directory(s) could not be read"),
            (DiscoveryGap::UnclassifiableEntry, "entry(s) could not be classified"),
            (
                DiscoveryGap::RepositoryMetadataUnavailable,
                "repository metadata source(s) unavailable",
            ),
        ] {
            let count = self.coverage.count(gap);
            if count > 0 {
                writeln!(out, "... discovery may be incomplete; {reason} ({count})").expect(WRITE_CANNOT_FAIL);
            }
        }
        if self.coverage.count(DiscoveryGap::CandidateCap) > 0 {
            writeln!(
                out,
                "... candidate list may be incomplete; candidate cap {} reached before all files were discovered",
                self.candidate_cap
            )
            .expect(WRITE_CANNOT_FAIL);
        }
        if self.skipped_overlong > 0 {
            let plural = if self.skipped_overlong == 1 { "" } else { "s" };
            writeln!(
                out,
                "... skipped {} overlong candidate path{plural}",
                self.skipped_overlong
            )
            .expect(WRITE_CANNOT_FAIL);
        }
    }

    /// The notes as text, one line per gap.
    #[must_use]
    pub fn text(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }
}

/// The answer to `mode=count`.
///
/// `notes` are the lines that say what the candidate set missed, written
/// before the count; `acquired_subset` says the count is of what was seen
/// rather than of everything.
#[must_use]
pub fn render_glob_count(pattern: &str, match_count: usize, notes: &str, acquired_subset: bool) -> String {
    let mut out = notes.to_owned();
    let qualifier = if acquired_subset { " (acquired subset)" } else { "" };
    writeln!(out, "[glob] count {match_count} matches for {pattern}{qualifier}").expect(WRITE_CANNOT_FAIL);
    out
}

/// The answer to `mode=matches`: the paths, one per line, after `notes`.
///
/// `truncated` says more paths matched than `matches` holds.
#[must_use]
pub fn render_glob_matches(pattern: &str, matches: &[String], truncated: bool, notes: &str) -> String {
    let mut out = notes.to_owned();
    if matches.is_empty() {
        writeln!(out, "[glob] no matches for {pattern}").expect(WRITE_CANNOT_FAIL);
        return out;
    }
    writeln!(out, "[glob] {} matches for {pattern}", matches.len()).expect(WRITE_CANNOT_FAIL);
    for entry in matches {
        writeln!(out, " - {entry}").expect(WRITE_CANNOT_FAIL);
    }
    if truncated {
        writeln!(out, "... truncated to first {} matches", matches.len()).expect(WRITE_CANNOT_FAIL);
    }
    out
}

#[cfg(test)]
mod tests;
