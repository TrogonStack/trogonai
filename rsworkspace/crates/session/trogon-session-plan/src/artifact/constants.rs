use std::time::Duration;

pub const MAX_AGENT_CONFIGURATION_BYTES: usize = 65_536;
pub const MAX_STORED_AGENT_CONFIGURATION_BYTES: usize = MAX_AGENT_CONFIGURATION_BYTES + 128;

pub(super) const ARTIFACT_STREAM_MAX_BYTES: i64 = 1024 * 1024 * 1024;
pub(super) const ARTIFACT_STREAM_MAX_MESSAGES: i64 = 1_000_000;
pub(super) const ARTIFACT_ACK_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const ARTIFACT_DUPLICATE_WINDOW: Duration = Duration::from_secs(120);
