/// The contract's outer ciphertext limit: 96 KiB.
pub const MAX_SEALED_SUBMISSION_BYTES: usize = 96 * 1024;

/// The typed intent is bounded separately so the outer ciphertext bound is
/// not silently reduced by a large wrapper.
pub const MAX_INTENT_BYTES: usize = 16 * 1024;

/// Maximum encoded request accepted before protobuf decoding. The extra 1 KiB
/// covers the outer protobuf framing around the bounded intent and ciphertext.
pub const MAX_REQUEST_BYTES: usize = MAX_SEALED_SUBMISSION_BYTES + MAX_INTENT_BYTES + 1024;

pub(super) const WIRE_DEPTH: usize = 24;

pub(super) const WIRE_FIELDS: usize = 4096;
