use channel_acp_port::{Platform, UserIdFormat};

/// The same platform the Telegram bridge is: the downloader reads the same
/// stream, bot token and account, so it is configured by the same variables.
pub const PLATFORM: Platform = Platform {
    channel: "telegram",
    name: "Telegram",
    env_prefix: "TELEGRAM",
    default_stream: "TELEGRAM",
    user_ids: UserIdFormat::Signed,
};

/// Durable consumer identity on the raw stream, its own beside the bridge's so
/// a slow download never holds a reply back (ADR#0044). A literal, like the
/// bridge's: JetStream keys the ack floor by it.
pub const INBOUND_DURABLE: &str = "channel-downloader-telegram";

/// How many updates are settled at once. Each holds at most one file in
/// memory, so this also bounds what the downloads hold together.
pub const CONCURRENT_DOWNLOADS: usize = 4;

pub const MAX_BYTES_VAR: &str = "CHANNEL_MEDIA_MAX_BYTES";
