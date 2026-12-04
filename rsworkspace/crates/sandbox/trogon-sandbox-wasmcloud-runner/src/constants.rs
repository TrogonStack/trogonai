/// Request header carrying the per-attempt invocation token.
pub const TOKEN_HEADER: &str = "x-trogon-run-token";

/// Environment variable holding the token the header must match.
pub const TOKEN_ENV: &str = "TROGON_RUN_TOKEN";

/// The only path served.
pub const RUN_PATH: &str = "/run";

/// The standard base64 alphabet.
pub(crate) const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Base64 padding character.
pub(crate) const PAD: char = '=';
