pub(super) const BUCKET_PREFIX: &str = "CHANNEL_VAULT_";
pub(super) const PAYLOAD_PREFIX: &str = "payload.";

pub(super) const NONCE_LEN: usize = 12;
pub(super) const KEY_LEN: usize = 32;
pub(super) const ENVELOPE_VERSION: u8 = 1;
pub(super) const MAX_PLAINTEXT_BYTES: usize = 2048;

pub(super) const CONTENT_KEY_INFO: &[u8] = b"trogon/channel-vault/content-key/v1";
pub(super) const LOCATOR_KEY_INFO: &[u8] = b"trogon/channel-vault/locator-key/v1";
pub(super) const CONTENT_AAD_LABEL: &[u8] = b"trogon/channel-vault/content/v1";
pub(super) const LOCATOR_LABEL: &[u8] = b"trogon/channel-vault/locator/v1";
