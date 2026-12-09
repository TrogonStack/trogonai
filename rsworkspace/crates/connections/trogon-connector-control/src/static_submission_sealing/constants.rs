/// Maximum ciphertext accepted by either static-submission request.
pub const MAX_SEALED_STATIC_SUBMISSION_BYTES: usize = 96 * 1024;
/// Maximum encoded typed intent accepted by the custody static-control wire.
pub const MAX_STATIC_SUBMISSION_INTENT_BYTES: u32 = 16 * 1024;
/// Maximum API-key material accepted by the static submission contract.
pub const MAX_STATIC_API_KEY_BYTES: usize = 65_536;
/// Maximum Basic username material accepted by the static submission contract.
pub const MAX_BASIC_USERNAME_BYTES: usize = 4_096;
/// Maximum Basic password material accepted by the static submission contract.
pub const MAX_BASIC_PASSWORD_BYTES: usize = 4_096;
