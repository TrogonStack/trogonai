/// Protected JetStream for sealed sender recovery records.
pub const SENDER_RECOVERY_STREAM: &str = "PROVIDER_SENDER_RECOVERIES";

pub(super) const FILTER_SUFFIX: &str = ".model_access.v1.sender_recovery.*.*";
pub(super) const KIND: &str = "trogonai.model_access.v1.SenderRecoveryRecord";
pub(super) const MAX_PLAINTEXT_BYTES: usize = 8192;
#[cfg(any(test, feature = "trusted-acp-peer"))]
pub(super) const MESSAGE_DOMAIN: &[u8] = b"trogonai.model_access.v1.sender_recovery";
