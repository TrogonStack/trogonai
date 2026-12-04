use channel_acp_port::{Platform, UserIdFormat};

/// What the shared settings need to know about Telegram. The channel token is
/// the first component of a KV key other channels' bridges write beside, so it
/// names the platform and nothing about any one process.
pub const PLATFORM: Platform = Platform {
    channel: "telegram",
    name: "Telegram",
    env_prefix: "TELEGRAM",
    default_stream: "TELEGRAM",
    user_ids: UserIdFormat::Signed,
};

/// What Telegram gives a file whose own media type it does not report.
pub const UNTYPED: &str = "application/octet-stream";

/// What teloxide makes of a file whose size Telegram does not report. The Bot
/// API serves nothing near it, so no real size is taken for it.
pub const UNREPORTED_SIZE: u32 = u32::MAX;
