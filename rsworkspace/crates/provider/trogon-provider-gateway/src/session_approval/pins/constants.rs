//! Bounds for exact Session approval pin JSON.

/// Lower-case hex length of one SHA-256 digest or Ed25519 public key.
pub(super) const HEX_LEN: usize = 64;

/// Digest algorithm committed by primary driver pins.
pub(super) const SHA256: &str = "sha256";

/// Maximum UTF-8 bytes for attempt, model, driver id and driver version.
pub(super) const MAX_ID_BYTES: usize = 128;

/// Maximum UTF-8 bytes for a translation contract message type.
pub(super) const MAX_MESSAGE_TYPE_BYTES: usize = 512;
