use channel_acp_port::{Platform, UserIdFormat};

/// What the shared settings need to know about Discord. The channel token is
/// the first component of a KV key other channels' bridges write beside, so it
/// names the platform and nothing about this process.
pub const PLATFORM: Platform = Platform {
    channel: "discord",
    name: "Discord",
    env_prefix: "DISCORD",
    default_stream: "DISCORD",
    user_ids: UserIdFormat::Unsigned,
};

/// Where the raw stream's `MESSAGE_CREATE` events are, unless
/// `DISCORD_INBOUND_SUBJECT` says otherwise.
pub const DEFAULT_INBOUND_SUBJECT: &str = "discord.message_create";

/// How long to wait for Discord to say whether a channel is a thread. A
/// lookup holds up admission of every message behind it, so it is kept short;
/// one that runs out is retried on redelivery.
pub const THREAD_LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// How long no lookup is attempted after one failed, so an unreachable Discord
/// costs each message a quick failure rather than a timeout.
pub const THREAD_LOOKUP_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(30);

/// The media type of an attachment Discord gives none.
pub const UNTYPED: &str = "application/octet-stream";

/// The bot's own snowflake in test `MESSAGE_CREATE` payloads.
pub const BOT: u64 = 900;

/// The author's snowflake in test `MESSAGE_CREATE` payloads.
pub const USER: u64 = 42;

/// A direct-message channel snowflake in test `MESSAGE_CREATE` payloads.
pub const DM_CHANNEL: u64 = 7001;

/// A guild channel snowflake in test `MESSAGE_CREATE` payloads.
pub const GUILD_CHANNEL: u64 = 8001;
