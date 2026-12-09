use std::time::Duration;

pub const LINEAR_IDENTITY_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub const LINEAR_IDENTITY_TOTAL_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const LINEAR_IDENTITY_URL: &str = "https://api.linear.app/graphql";
