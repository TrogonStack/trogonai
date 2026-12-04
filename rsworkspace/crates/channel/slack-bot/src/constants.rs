use std::time::Duration;

/// Maximum characters per message chunk. OpenClaw default is 4 000; Slack's
/// hard limit on `text` fields is higher, but 4 000 leaves room for mrkdwn
/// expansion.
pub const SLACK_TEXT_LIMIT: usize = 4000;

/// Maximum image size that will be base64-encoded and forwarded to the agent.
/// Matches the practical limit for Claude's vision API.
pub const MAX_IMAGE_BYTES: u64 = 5_000_000;

/// Slack rate limit for `chat.postMessage`: ~1 request/second per channel.
/// We use a conservative global delay to stay safely below the limit.
pub const POST_MESSAGE_DELAY: Duration = Duration::from_millis(1_100);

pub const SLACK_API_BASE: &str = "https://slack.com";
