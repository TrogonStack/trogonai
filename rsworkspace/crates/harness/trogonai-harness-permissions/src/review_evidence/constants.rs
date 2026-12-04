pub(super) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

/// The largest one evidence field may be, in bytes.
pub const MAX_ACTION_FIELD_BYTES: usize = 64 * 1024;

/// The largest the whole diff may be, in bytes.
pub const MAX_REVIEW_EVIDENCE_BYTES: usize = MAX_ACTION_FIELD_BYTES;

/// How many review rows are read at a time.
pub(super) const REVIEW_VIEWPORT_ROWS: usize = 128;

/// Stands in for the middle of a field that did not fit.
pub(super) const OMITTED_MARKER: &str = " ...[evidence omitted]... ";

/// Stands in for a field that should have been here.
pub(super) const UNAVAILABLE: &str = "[evidence unavailable]";

/// The largest proven current branch one packet may carry, in bytes.
pub const CURRENT_BRANCH_MAX_BYTES: usize = 255;

/// The largest terminal receiver screen snapshot one packet may carry.
pub(super) const RECEIVER_SCREEN_MAX_BYTES: usize = 2 * 1024;
