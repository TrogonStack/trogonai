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

/// The gateway's subject prefix for the same integration, `slack-{id}`.
pub const DEFAULT_SUBJECT_PREFIX: &str = "slack-primary";

/// Durable consumer identity on the inbound stream. JetStream keys the ack
/// floor by this string, so it is deployment state rather than a build
/// artifact name.
pub const INBOUND_DURABLE: &str = "channel-bridge-slack";

/// The Slack Web API.
pub const SLACK_API: &str = "https://slack.com/api";

/// How much of a reply goes in one message, in UTF-16 code units. Slack takes
/// far longer messages but recommends staying under 4000 characters, and
/// escaping can lengthen a chunk after it is cut.
pub const TEXT_CHUNK_LIMIT: usize = 3500;

/// How often a reply being written is edited. `chat.update` is limited to
/// about fifty calls a minute per workspace, shared by every conversation the
/// bot is answering, so a chat edits no more than every three seconds.
pub const EDIT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(3);

/// The longest a rate-limited call waits before its one retry.
pub const MAX_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(30);
