/// The most bytes one text argument of a file mutation may carry.
pub const MAX_ARGUMENT_CONTENT_BYTES: usize = 4 * 1024 * 1024;

/// The most replacements one `edit_file` call may carry. Each one rescans the
/// file, so the bound keeps a call's work proportional to a few file reads.
pub const MAX_EDITS_PER_CALL: usize = 64;
