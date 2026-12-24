/// The longest tool name the manifest accepts.
pub const MAX_NAME_BYTES: usize = 64;

/// The longest description the manifest accepts.
pub const MAX_DESCRIPTION_BYTES: usize = 64 * 1024;

/// The largest schema JSON the manifest accepts.
pub const MAX_SCHEMA_BYTES: usize = 64 * 1024;

/// Maximum started identities retained for one session's current turn.
pub const MAX_RETAINED_HOST_CALLS: usize = 4096;
