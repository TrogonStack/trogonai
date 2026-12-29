//! team-channel CLI configuration values.

use std::time::Duration;

pub(super) const DIRECTORY_LIMIT: usize = 4096;
pub(super) const PAGE_SIZE: u32 = 128;
pub(super) const POST_TO_CHANNEL: &str = "post_to_channel";

pub(super) const URL: &str = "TEAM_OPERATIONS_NATS_URL";
pub(super) const CREDS: &str = "TEAM_OPERATIONS_NATS_CREDS";
pub(super) const NKEY: &str = "TEAM_OPERATIONS_NATS_NKEY";
pub(super) const CA: &str = "TEAM_OPERATIONS_NATS_CA";
pub(super) const INBOX_PREFIX: &str = "_INBOX.team_tool_reader";
pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
