/// Protected JetStream for sealed sender recovery records.
pub const SENDER_RECOVERY_STREAM: &str = trogon_session_store::PROVIDER_SENDER_RECOVERIES_STREAM;

#[cfg(any(test, feature = "trusted-acp-peer"))]
pub(super) const FILTER_SUFFIX: &str = trogon_session_store::PROVIDER_SENDER_RECOVERY_FILTER_SUFFIX;
#[cfg(any(test, feature = "trusted-acp-peer"))]
pub(super) const KIND: &str = "trogonai.model_access.v1.SenderRecoveryRecord";
#[cfg(any(test, feature = "trusted-acp-peer"))]
pub(super) const MAX_PLAINTEXT_BYTES: usize = 8192;
#[cfg(any(test, feature = "trusted-acp-peer"))]
pub(super) const MESSAGE_DOMAIN: &[u8] = b"trogonai.model_access.v1.sender_recovery";
