/// The longest a session identifier may be.
///
/// The limit on a single filename component nearly everywhere, so an identifier
/// that fits here is a directory name that fits on disk.
pub const MAX_SESSION_ID_BYTES: usize = 255;

/// The longest a work identifier may be.
pub const MAX_WORK_ID_BYTES: usize = 128;

/// The longest a contract or check identifier may be.
pub const MAX_CONTRACT_ID_BYTES: usize = 64;
