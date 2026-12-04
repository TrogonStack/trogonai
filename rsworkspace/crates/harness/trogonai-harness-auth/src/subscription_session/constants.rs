/// How long before an access token expires it is treated as expired.
pub(super) const EXPIRY_SKEW_MS: i64 = 60 * 1000;

/// The record format this build reads and writes.
pub const SCHEMA_VERSION: i64 = 1;

/// How much of an auth file is worth reading.
pub const MAX_AUTH_FILE_BYTES: usize = 64 * 1024;
