/// The name the model calls the tool by.
pub const READ_TOOL_NAME: &str = "read";

/// What the model is told the tool does.
pub(super) const DESCRIPTION: &str = "Read a text file in the workspace. Returns its lines from `offset` for `limit` lines, \
or the whole file when neither is given. When the lines are too long to return whole, the last of them are kept and a note \
says how much was left out; a read that stops before the end of the file says which offset to read on from.";

/// The argument holding the first line to read, counted from 1.
pub(super) const OFFSET_FIELD: &str = "offset";

/// What the model is told `offset` is.
pub(super) const OFFSET_DESCRIPTION: &str = "The first line to read, counted from 1. Defaults to 1.";

/// The argument holding how many lines to read.
pub(super) const LIMIT_FIELD: &str = "limit";

/// What the model is told `limit` is.
pub(super) const LIMIT_DESCRIPTION: &str = "How many lines to read. Defaults to the rest of the file.";

/// What a read of an empty file returns.
pub(super) const EMPTY_FILE: &str = "[the file is empty]";

/// The largest file the tool reads, in bytes.
pub(super) const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
