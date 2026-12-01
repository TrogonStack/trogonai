use channel_acp_port::{Platform, UserIdFormat};

/// What the shared settings need to know about Telegram. The channel token is
/// the first component of a KV key other channels' bridges write beside, so it
/// names the platform and nothing about this process.
pub const PLATFORM: Platform = Platform {
    channel: "telegram",
    name: "Telegram",
    env_prefix: "TELEGRAM",
    default_stream: "TELEGRAM",
    user_ids: UserIdFormat::Signed,
};

/// Durable consumer identity on the inbound stream. JetStream keys the ack
/// floor by this string, so it is deployment state rather than a build
/// artifact name: a literal here means a future crate rename cannot silently
/// strand every deployment's position in the stream.
pub const INBOUND_DURABLE: &str = "channel-bridge-telegram";

/// The Telegram limit for a single message, counted in UTF-16 code units.
pub const TEXT_CHUNK_LIMIT: usize = 4096;

/// How often a reply being written is edited. Telegram allows a group about
/// twenty messages a minute, edits included, so one every three seconds keeps a
/// long reply moving without being throttled.
pub const EDIT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(3);
