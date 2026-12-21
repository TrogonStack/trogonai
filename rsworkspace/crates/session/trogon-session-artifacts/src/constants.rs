/// The chunk and manifest hash algorithm, as named on the wire.
pub const SHA256: &str = "sha256";

/// Bytes read from an artifact at a time while hashing it.
pub(crate) const READ_BUFFER_BYTES: usize = 64 * 1024;
