/// The most of a checksum document the runtime will read.
pub const MAX_CHECKSUM_BYTES: usize = 4096;

/// The number of characters in a hex-encoded SHA-256 digest.
pub(crate) const DIGEST_HEX_LEN: usize = 64;
