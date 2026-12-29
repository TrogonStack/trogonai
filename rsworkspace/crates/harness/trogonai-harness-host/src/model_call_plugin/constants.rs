/// The most excerpts a request may carry.
pub const MAX_EXCERPTS: usize = 8;

/// The longest excerpt a request may carry.
pub const MAX_EXCERPT_BYTES: usize = 2 * 1024;

/// The longest text a plugin may append to a request.
pub const MAX_APPEND_BYTES: usize = 4 * 1024;

/// The longest notice a plugin may give after a call.
pub const MAX_NOTICE_BYTES: usize = 512;
