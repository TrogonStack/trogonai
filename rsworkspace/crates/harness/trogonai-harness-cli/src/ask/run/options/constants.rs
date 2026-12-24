//! Constants for the `ask::run::options` module.

/// The most a `--permissions-file` may hold. A rule file is a few lines; a
/// larger one is a mistake, and reading it whole would be the cost of one.
pub(crate) const PERMISSIONS_FILE_BYTE_LIMIT: u64 = 1024 * 1024;
