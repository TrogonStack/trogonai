use std::time::Duration;

pub(super) const MAX_ISSUANCE_AGE: Duration = Duration::from_secs(300);
pub(super) const SCOPES: [&str; 1] = ["openid"];
