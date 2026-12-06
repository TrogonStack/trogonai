use super::Duration;

/// The schema version a store this runtime can read carries.
pub(super) const SCHEMA_VERSION: i64 = 1;

/// The largest a credential store may be, read or written.
pub const MAX_STORE_BYTES: usize = 1024 * 1024;

/// The file whose lock says who is allowed to change the store.
pub(super) const LOCK_FILE_NAME: &str = "credentials.lock";

/// How long to wait for another runtime that is already changing the store.
pub const MUTATION_LOCK_WAIT: Duration = Duration::from_millis(2_000);

/// Why writing the credential document cannot fail.
pub(super) const SERIALIZE_CANNOT_FAIL: &str = "serializing a credential document cannot fail";
