use channel_acp_port::{Platform, UserIdFormat};

/// What the shared settings need to know about Slack. The channel token is the
/// first component of a KV key other channels' bridges write beside, so it
/// names the platform and nothing about this process.
pub const PLATFORM: Platform = Platform {
    channel: "slack",
    name: "Slack",
    env_prefix: "SLACK",
    // The gateway names an integration's stream `SLACK_{ID}`; `primary` is the
    // integration its sample configuration declares.
    default_stream: "SLACK_PRIMARY",
    user_ids: UserIdFormat::Token,
};

/// Durable consumer identity on the inbound stream. JetStream keys the ack
/// floor by this string, so it is deployment state rather than a build
/// artifact name.
pub const INBOUND_DURABLE: &str = "channel-bridge-slack";

/// The Slack Web API, unless `SLACK_API_BASE_URL` names another (GovSlack).
pub const SLACK_API: &str = "https://slack.com/api";

/// How much of a reply goes in one message, in UTF-16 code units. Slack takes
/// far longer messages but recommends staying under 4000 characters, and
/// escaping can lengthen a chunk after it is cut.
pub const TEXT_CHUNK_LIMIT: usize = 3500;

/// How often a reply being written is edited, in one conversation. Every
/// conversation's edits also share the workspace-wide limit in
/// [`UPDATE_EVERY`], which the client enforces.
pub const EDIT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(3);

/// The longest a rate-limited call waits before its one retry.
pub const MAX_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(30);

/// Spacing between `chat.update` calls across the whole workspace: Slack allows
/// about fifty a minute, shared by every conversation the bot is answering.
pub const UPDATE_EVERY: std::time::Duration = std::time::Duration::from_millis(1200);

/// Spacing between `chat.postMessage` calls in one channel, which Slack limits
/// to about one a second.
pub const POST_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

/// The longest a Web API call may take before it is given up as hung, so a
/// stalled Slack cannot hold a conversation forever.
pub const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
