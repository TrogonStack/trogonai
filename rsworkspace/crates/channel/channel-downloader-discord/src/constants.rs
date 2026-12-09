use channel_downloader::MaxBytes;

/// This downloader's durable on the raw Discord stream (see
/// `channel_downloader::Platform::durable`).
pub const INBOUND_DURABLE: &str = "channel-downloader-discord";

/// The largest file fetched by default, 25 MiB. Discord lets a sender upload
/// more than this on some plans; a deployment that wants those files raises
/// `CHANNEL_MEDIA_MAX_BYTES`.
pub const DEFAULT_MAX_BYTES: MaxBytes = MaxBytes::mebibytes(25);
