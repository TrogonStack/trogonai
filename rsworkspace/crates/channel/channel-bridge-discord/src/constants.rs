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

/// Durable consumer identity on the inbound stream. JetStream keys the ack
/// floor by this string, so it is deployment state rather than a build
/// artifact name.
pub const INBOUND_DURABLE: &str = "channel-bridge-discord";

/// Discord's limit for one message's content. Discord documents it in
/// characters; chunks are measured in UTF-16 code units, which is never fewer,
/// so a chunk fits however Discord counts.
pub const TEXT_CHUNK_LIMIT: usize = 2000;

/// How often a reply being written is edited. Discord allows a channel about
/// five message edits every five seconds; one a second and a half stays well
/// inside that alongside the bot's other traffic.
pub const EDIT_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1500);

/// How long to wait for Discord to say whether a channel is a thread. A
/// lookup holds up admission of every message behind it, so it is kept short;
/// one that runs out is retried on redelivery.
pub const THREAD_LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// How long no lookup is attempted after one failed, so an unreachable Discord
/// costs each message a quick failure rather than a timeout.
pub const THREAD_LOOKUP_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(30);
