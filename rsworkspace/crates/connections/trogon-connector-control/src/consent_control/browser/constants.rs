use std::time::Duration;

pub const BROWSER_PROOFS_BUCKET: &str = "MODEL_OAUTH_BROWSER_PROOFS";
pub(super) const MAX_AGE: Duration = Duration::from_secs(600);
