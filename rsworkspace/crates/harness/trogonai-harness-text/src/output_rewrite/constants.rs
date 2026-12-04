pub(super) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

/// A run shorter than this is kept: the marker would save little or nothing.
pub(super) const MIN_COLLAPSED_RUN: usize = 3;

/// How many locations of a collapsed warning the marker names.
pub(super) const MAX_LISTED_LOCATIONS: usize = 8;

/// The progress verbs cargo prints, right-aligned, before each unit of work.
///
/// `Adding` is left out on purpose: `cargo add` and a lockfile update report
/// with it which version of a dependency was chosen, which is a result rather
/// than progress.
pub(super) const CARGO_PROGRESS_VERBS: [&str; 12] = [
    "Compiling",
    "Checking",
    "Downloaded",
    "Downloading",
    "Fresh",
    "Blocking",
    "Updating",
    "Locking",
    "Documenting",
    "Packaging",
    "Verifying",
    "Unpacking",
];
