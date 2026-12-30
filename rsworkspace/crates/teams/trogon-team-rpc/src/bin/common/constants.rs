use std::time::Duration;

pub(super) const URL: &str = "TEAM_OPERATIONS_NATS_URL";
pub(super) const CREDS: &str = "TEAM_OPERATIONS_NATS_CREDS";
pub(super) const NKEY: &str = "TEAM_OPERATIONS_NATS_NKEY";
pub(super) const CA: &str = "TEAM_OPERATIONS_NATS_CA";
pub(super) const INBOX_PREFIX: &str = "_INBOX.team_tool_reader";
pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
