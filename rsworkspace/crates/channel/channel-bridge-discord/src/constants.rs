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
