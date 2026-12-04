use std::num::NonZeroU64;

use channel_downloader::MaxBytes;

/// This downloader's durable on the raw Discord stream (see
/// `channel_downloader::Platform::durable`).
pub const INBOUND_DURABLE: &str = "channel-downloader-discord";

/// The largest file fetched by default. Discord lets a sender upload more than
/// this on some plans; a deployment that wants those files raises
/// `CHANNEL_MEDIA_MAX_BYTES`.
pub const DEFAULT_MAX_BYTES: MaxBytes = MaxBytes::new(NonZeroU64::MIN.saturating_add(25 * 1024 * 1024 - 1));
