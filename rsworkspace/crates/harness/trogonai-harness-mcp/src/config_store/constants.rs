/// The most of a configuration file that is read before it stops being one
/// anybody wrote by hand.
pub(super) const MAX_CONFIG_BYTES: usize = 1024 * 1024;

/// How long profile mutation waits for its advisory lock.
pub const PROFILE_LOCK_DEADLINE_MS: u64 = 2_000;

/// Slack's hosted MCP service, which is both the preset's endpoint and the
/// resource its OAuth grant is issued for.
pub const SLACK_ENDPOINT: &str = "https://mcp.slack.com/mcp";
