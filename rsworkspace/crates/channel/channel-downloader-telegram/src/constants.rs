use std::num::NonZeroU64;

use channel_downloader::MaxBytes;

/// This downloader's durable on the raw Telegram stream (see
/// `channel_downloader::Platform::durable`).
pub const INBOUND_DURABLE: &str = "channel-downloader-telegram";

/// The largest file fetched by default: the most the public Bot API serves to
/// a bot. A larger limit means something only against a self-hosted Bot API
/// server.
pub const BOT_API_MAX_BYTES: MaxBytes = MaxBytes::new(NonZeroU64::MIN.saturating_add(20 * 1024 * 1024 - 1));
