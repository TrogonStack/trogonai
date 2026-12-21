/// The only transit key type this adapter signs with: ES256 needs P-256.
pub(super) const ECDSA_P256_KEY_TYPE: &str = "ecdsa-p256";
/// ES256 signs the SHA-256 digest of the JWS signing input.
pub(super) const HASH_ALGORITHM: &str = "sha2-256";
/// Returns the JWS `r || s` encoding rather than ASN.1 DER.
pub(super) const MARSHALING_ALGORITHM: &str = "jws";
pub(super) const PEM_HEADER: &str = "-----BEGIN PUBLIC KEY-----";
pub(super) const PEM_FOOTER: &str = "-----END PUBLIC KEY-----";
