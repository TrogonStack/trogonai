use std::time::Duration;

pub(super) const MAX_ATTESTATION_BYTES: usize = 64 * 1024;
pub(super) const ATTESTATION_TIMEOUT: Duration = Duration::from_secs(5);

// Bound independent stream lookups even for objects composed of short reads.
pub(super) const MAX_EVIDENCE_CHUNKS: usize = 64;
pub(super) const MAX_METADATA_BYTES: usize = 64 * 1024;
pub(super) const OBJECT_NUID_LENGTH: usize = 22;
pub(super) const EVIDENCE_DOMAIN: &[u8] = b"trogonai.ready-evidence.v1\0";
