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

/// The subject prefix of the gateway's sample `primary` integration, unless
/// `SLACK_INBOUND_SUBJECT_PREFIX` names another.
pub const DEFAULT_SUBJECT_PREFIX: &str = "slack-primary";

/// The Slack Web API, unless `SLACK_API_BASE_URL` names another (GovSlack).
pub const SLACK_API: &str = "https://slack.com/api";

/// Where Slack serves the files in its messages, unless
/// `SLACK_FILES_BASE_URL` names another (GovSlack).
pub const SLACK_FILES: &str = "https://files.slack.com";

/// The media type of a file Slack gives none.
pub const UNTYPED: &str = "application/octet-stream";

/// The message subtype Slack gives a message that shares a file. The one
/// subtype that is still something a person said.
pub const FILE_SHARE: &str = "file_share";
