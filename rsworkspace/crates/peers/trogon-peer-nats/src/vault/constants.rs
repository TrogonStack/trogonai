pub(super) const BUCKET_PREFIX: &str = "PEER_VAULT_";
pub(super) const CONTENT_PREFIX: &str = "content.";
pub(super) const PRESENTATION_PREFIX: &str = "presentation.";
pub(super) const ORPHAN_PREFIX: &str = "orphan.";

pub(super) const NONCE_LEN: usize = 12;
pub(super) const KEY_LEN: usize = 32;
pub(super) const ENVELOPE_VERSION: u8 = 1;

pub(super) const CONTENT_KEY_INFO: &[u8] = b"trogon/peer-vault/content-key/v1";
pub(super) const FINGERPRINT_KEY_INFO: &[u8] = b"trogon/peer-vault/fingerprint-key/v1";
pub(super) const LOCATOR_KEY_INFO: &[u8] = b"trogon/peer-vault/locator-key/v1";
pub(super) const PRESENTATION_KEY_INFO: &[u8] = b"trogon/peer-vault/presentation-key/v1";
pub(super) const CONTENT_AAD_LABEL: &[u8] = b"trogon/peer-vault/content/v1";
pub(super) const PRESENTATION_AAD_LABEL: &[u8] = b"trogon/peer-vault/presentation/v1";
pub(super) const LOCATOR_LABEL: &[u8] = b"trogon/peer-vault/locator/v1";
pub(super) const SEMANTIC_LABEL: &[u8] = b"trogon/peer-vault/semantic/v1";
