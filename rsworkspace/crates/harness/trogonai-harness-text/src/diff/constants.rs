/// How many unchanged lines surround a change in [`format_unified`].
pub const CONTEXT_LINES: usize = 2;

/// How many rows a bounded preview may hold, elision included.
pub const MAX_PREVIEW_LINES: usize = 6;

/// How long a path may be in an encoded preview.
pub const MAX_ENCODED_PATH_BYTES: usize = 4 * 1024;

/// How long one escaped row may be in an encoded preview.
pub const MAX_ENCODED_LINE_BYTES: usize = 4 * 1024;

/// How long every escaped row of one preview may be together.
pub const MAX_ENCODED_PREVIEW_BYTES: usize = 24 * 1024;

/// How long a label describing a change may be.
pub const MAX_ENCODED_LABEL_BYTES: usize = 4 * 1024;

/// How much of a request one file's projected change may occupy.
pub const MAX_REQUEST_PROJECTION_BYTES: usize = 32 * 1024;

pub(super) const MAX_DISPLAY_LINES: usize = 6;

pub(super) const CANONICAL_MAX_INDEXED_LINES: usize = 16_384;

pub(super) const CANONICAL_MAX_MATRIX_CELLS: usize = 1_000_000;

pub(super) const TRAILING_NEWLINE_ADDED_MARKER: &[u8] = b"(trailing newline added)";

pub(super) const TRAILING_NEWLINE_REMOVED_MARKER: &[u8] = b"(trailing newline removed)";

pub(super) const NO_CHANGES_NOTICE: &[u8] = b"No changes";

/// How many unchanged lines a review shows on either side of a change.
pub const REVIEW_CONTEXT_LINES: usize = 5;

/// What a review says when the two versions hold the same content.
pub(super) const NO_CONTENT_CHANGES_NOTICE: &[u8] = b"No content changes";

/// The most rows one run of unchanged lines can turn into.
pub(super) const MAX_RUN_ROWS: usize = 2 * REVIEW_CONTEXT_LINES + 1;

/// The escape a terminal reads as the start of a diff block.
pub const DIFF_BLOCK_START_PREFIX: &[u8] = b"\x1b]9050;";

/// The escape a terminal reads as the end of one.
pub const DIFF_BLOCK_END_PREFIX: &[u8] = b"\x1b]9051;";

pub(super) const OSC_BELL: u8 = 0x07;
