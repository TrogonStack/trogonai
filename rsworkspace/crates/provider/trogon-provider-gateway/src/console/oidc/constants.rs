use std::time::Duration;

pub(super) const MAX_DOCUMENT_BYTES: usize = 256 * 1024;
pub(super) const MAX_ISSUANCE_AGE: Duration = Duration::from_secs(300);
