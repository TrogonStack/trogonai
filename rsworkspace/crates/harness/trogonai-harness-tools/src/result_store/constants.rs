pub(super) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

/// Above this, a result is written out of line rather than kept in the transcript.
pub const LARGE_RESULT_THRESHOLD_BYTES: usize = trogonai_harness_types::DurableToolText::OUT_OF_LINE_ABOVE_BYTES;

/// How much of an out-of-line result is shown in its place.
pub const PREVIEW_BYTES: usize = 4 * 1024;

/// How much of a stored result one pass of a whole-file read takes.
pub const FULL_READ_CHUNK_BYTES: usize = 64 * 1024;

/// The most a stored result may be when it is read back whole.
pub const STORED_TEXT_MAX_BYTES: usize = trogonai_harness_types::DurableToolText::MAX_BYTES;

/// The most encoded image bytes one stored image artifact may hold.
pub const MAX_RESULT_FRAME_BYTES: usize = 8 * 1024 * 1024;

/// The suffix every stored result is written under.
pub(super) const RESULT_SUFFIX: &str = ".txt";

/// How much of a tool's name a handle carries.
pub(super) const TOOL_NAME_BUDGET: usize = 48;

/// What a handle is called when the tool's name says nothing usable.
pub(super) const UNNAMED_TOOL: &str = "call";

/// How many matching lines a search of a stored result answers with.
pub(super) const SEARCH_MATCH_LIMIT: usize = 50;

/// What a search with matches ends on, so a read can start at a match's line rather than at a
/// guessed byte.
pub(super) const MATCH_READ_HINT: &str = "[read from a matching line with start_line=<number>]\n";
