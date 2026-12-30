use std::time::Duration;

use buffa::MessageName;
use trogon_session_store::wire;

pub(super) const MAX_ATTESTATION_BYTES: usize = 64 * 1024;
pub(super) const ATTESTATION_TIMEOUT: Duration = Duration::from_secs(5);

// Bound independent stream lookups even for objects composed of short reads.
pub(super) const MAX_EVIDENCE_CHUNKS: usize = 64;
pub(super) const MAX_METADATA_BYTES: usize = 64 * 1024;
pub(super) const OBJECT_NUID_LENGTH: usize = 22;
pub(super) const EVIDENCE_DOMAIN: &[u8] = b"trogonai.ready-evidence.v1\0";

pub const PRIMARY_INVOCATIONS_STREAM: &str = "PROVIDER_PRIMARY_INVOCATIONS";
pub const PRIMARY_INVOCATIONS_SUBJECTS: &str = "model-access.invocations.primary.*.*";
pub(super) const ACK_TIMEOUT: Duration = Duration::from_secs(5);

pub const PRIMARY_COMPLETIONS_STREAM: &str = trogon_session_store::PROVIDER_PRIMARY_COMPLETIONS_STREAM;
pub(super) const COMPLETION_FILTER_SUFFIX: &str = trogon_session_store::PROVIDER_PRIMARY_COMPLETION_FILTER_SUFFIX;
pub(super) const COMPLETION_KIND: &str = wire::CompleteAssistantMessage::FULL_NAME;

pub(super) const MAX_LIFETIME: Duration = Duration::from_secs(60);
pub(super) const MAX_INVOCATIONS: usize = 1024;
pub(super) const ANTHROPIC_VERSION: &str = "2023-06-01";
pub(super) const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
pub(super) const MAX_CONVERSE_JSON_BYTES: usize = 512 * 1024;
pub(super) const COMPLETION_METADATA_BYTES: usize = 1024;

#[cfg(not(test))]
pub(super) const PROVIDER_TIMEOUT: Duration = Duration::from_secs(120);
