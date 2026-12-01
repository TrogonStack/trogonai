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
/// memory, so this also bounds what the downloads hold together. The rest of
/// what the consumer has handed over waits, marked in progress meanwhile.
pub const CONCURRENT_DOWNLOADS: usize = 4;

/// How long the first retry of a failed fetch, or of a file in a chat the
/// bridge may yet open, waits. Doubling over the
/// consumer's deliveries, it gives a platform that is having a bad minute over
/// a minute, and a reader still hears of the failure while it can matter.
pub const RETRY_PAUSE: std::time::Duration = std::time::Duration::from_secs(5);

/// How long one Bot API request may take, a file's download included. A fetch
/// holds a slot and keeps its update marked in progress, so nothing else would
/// end one that stalls. Long enough for the largest file the public Bot API
/// serves over a slow link.
pub const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

pub const MAX_BYTES_VAR: &str = "CHANNEL_MEDIA_MAX_BYTES";

/// What Telegram gives a file whose own media type it does not report.
pub const UNTYPED: &str = "application/octet-stream";

/// What teloxide makes of a file whose size Telegram does not report. The Bot
/// API serves nothing near it, so no real size is taken for it.
pub const UNREPORTED_SIZE: u32 = u32::MAX;
