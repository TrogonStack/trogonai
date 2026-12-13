/// Above this, a result is written out of line rather than kept in the transcript.
///
/// File reads get no higher threshold. Keeping a `read_file` result whole up to
/// 32 KiB was tried: on qwen3.6-35b-a3b the model then paged a 25 KB log in
/// whole 400-line reads that every later request carried, and input across 27
/// small tasks rose 65% (2.32M to 3.84M tokens) while passes fell from 27 to 24.
/// The preview is what turns it to `grep` instead.
pub const LARGE_RESULT_THRESHOLD_BYTES: usize = trogonai_harness_types::DurableToolText::OUT_OF_LINE_ABOVE_BYTES;

/// Above this, a `read_file` result is written out of line.
///
/// Most previewed reads were 7 to 12 KB, and the model usually read the file
/// again for the middle the preview hid. 12 KiB keeps most of them whole.
pub const READ_FILE_THRESHOLD_BYTES: usize = 12 * 1024;

/// How much of an out-of-line result is shown in its place.
pub const PREVIEW_BYTES: usize = 3 * 1024;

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
