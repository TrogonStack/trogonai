/// How much of an image moves between the source and the snapshot at a time.
pub(super) const TRANSFER_BUFFER_BYTES: usize = 64 * 1024;

/// How many of a snapshot's first bytes decide its format.
pub(super) const HEADER_BYTES: usize = 64;

/// How many names a temporary directory will try before giving up.
pub(super) const TEMP_DIRECTORY_ATTEMPTS: usize = 16;
