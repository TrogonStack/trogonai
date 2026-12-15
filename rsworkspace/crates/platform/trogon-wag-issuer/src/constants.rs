use std::time::Duration;

/// The grant's JWS `typ`, used for nothing else (draft-carleton-workload-authz-grant).
pub const WAG_TYP: &str = "oauth-wag+jwt";

/// A grant is spent at once, in one token request; it is never cached.
/// Sixty seconds tolerates a slow token endpoint and keeps receivers' `jti`
/// stores small, well inside the five-minute cap common receivers apply.
pub const GRANT_LIFETIME: Duration = Duration::from_secs(60);

/// `nbf` sits this far before `iat`, for receivers whose clocks run behind.
pub const NOT_BEFORE_SKEW: Duration = Duration::from_secs(15);

/// A new key version is published this long before it signs anything, so
/// every receiver's cached key set has it first.
pub const PUBLISH_LEAD: Duration = Duration::from_secs(24 * 60 * 60);

/// A version that stopped signing stays published this long afterwards.
pub const RETAIN_AFTER_RETIREMENT: Duration = Duration::from_secs(24 * 60 * 60);

/// Receivers that upload key sets cap them; Google's limit is eight.
pub const MAX_PUBLISHED_KEYS: usize = 8;

/// How long a receiver may cache the key set.
pub const KEY_SET_MAX_AGE: Duration = Duration::from_secs(300);

/// `jti` entropy, in bytes.
pub const JTI_BYTES: usize = 16;

/// Discovery document path under the issuer URL.
pub const DISCOVERY_PATH: &str = ".well-known/openid-configuration";

/// Key set path under the issuer URL.
pub const KEY_SET_PATH: &str = "jwks.json";

/// DER prefix of a P-256 SubjectPublicKeyInfo, before the 65-byte
/// uncompressed point (RFC 5480).
pub(crate) const P256_SPKI_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce,
    0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];
