/// The name the model calls the tool by.
pub const READ_TOOL_NAME: &str = "read";

/// What the model is told the tool does.
pub(super) const DESCRIPTION: &str = "Read a text file in the workspace. Returns its lines from `offset` for `limit` lines, \
or the whole file when neither is given. When the selected lines are too long to return whole, the first of them are kept and a note \
says which offset to continue from; a read that stops before the end of the file says which offset to read on from. Images are returned as attachments.";

/// The argument holding the first line to read, counted from 1.
pub(super) const OFFSET_FIELD: &str = "offset";

/// What the model is told `offset` is.
pub(super) const OFFSET_DESCRIPTION: &str = "The first line to read, counted from 1. Defaults to 1.";

/// The argument holding how many lines to read.
pub(super) const LIMIT_FIELD: &str = "limit";

/// What the model is told `limit` is.
pub(super) const LIMIT_DESCRIPTION: &str = "How many lines to read. Defaults to the rest of the file.";

/// The largest file the tool reads, in bytes.
pub(super) const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// The most lines a text read keeps from the requested offset.
pub(super) const MAX_LINES: usize = 2_000;

/// The most bytes a text read keeps from the requested offset.
pub(super) const MAX_BYTES: usize = 50 * 1024;

/// The note that names a BMP this host cannot convert for the model.
pub(super) const BMP_OMITTED: &str = "[Image omitted: could not be converted to a supported inline image format.]";
