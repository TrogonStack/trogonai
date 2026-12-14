// Registration, activation and revocation are the supported transitions.
pub(super) const SUPPORTED_HISTORY_LENGTH: u64 = 3;
pub(super) const CUSTODY_STREAM: &str = "PROVIDER_CREDENTIAL_CUSTODY";
pub(super) const CUSTODY_PREFIX: &str = "model-access.custody.credentials";
pub(super) const CUSTODY_SUBJECTS: &str = "model-access.custody.credentials.*.*";
pub(super) const MAX_CUSTODY_RECORD_BYTES: usize = 4096;
