use crate::output_shape::{FREEHAND_MAX_CHARS, PI_MAX_BYTES};

/// The ceiling on one tool result once a style's own tool has shaped it.
///
/// A style's tools shape what they return themselves, so the loop's own cut
/// sits far above any of them and never trims a result a second time.
pub const RAISED_TOOL_RESULT_BYTES: usize = 256 * 1024;

// A character takes at most four bytes, so the ceiling stays above every
// shape a style's tool may return.
const _: () = assert!(RAISED_TOOL_RESULT_BYTES > FREEHAND_MAX_CHARS * 4 && RAISED_TOOL_RESULT_BYTES > PI_MAX_BYTES);

/// The one mode a composed launch offers.
pub(super) const MODE_ID: &str = "style";

/// Entries one listing may return. A composed launch offers no listing tool.
pub(super) const MAX_LIST_ENTRIES: usize = 100;

/// Bytes one file read may return. A composed launch offers no read tool.
pub(super) const MAX_READ_FILE_BYTES: usize = 50 * 1024;

/// Lines one file read may return.
pub(super) const MAX_READ_FILE_LINES: usize = 400;

/// The longest line a file read returns whole.
pub(super) const MAX_READ_FILE_LINE_LEN: usize = 2_000;

/// Earlier turns a session keeps; zero keeps every one.
pub(super) const EVERY_HISTORY_TURN: usize = 0;
