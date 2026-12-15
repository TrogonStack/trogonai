use std::time::Duration;

pub(super) const MAX_ATTESTATION_BYTES: usize = 64 * 1024;
pub(super) const ATTESTATION_TIMEOUT: Duration = Duration::from_secs(5);
