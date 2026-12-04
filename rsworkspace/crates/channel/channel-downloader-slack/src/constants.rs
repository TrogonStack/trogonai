use channel_downloader::MaxBytes;

/// This downloader's durable on the raw Slack stream (see
/// `channel_downloader::Platform::durable`).
pub const INBOUND_DURABLE: &str = "channel-downloader-slack";

/// The largest file fetched by default, 25 MiB. Slack takes uploads of up to
/// a gigabyte; a deployment that wants those files raises
/// `CHANNEL_MEDIA_MAX_BYTES`.
pub const DEFAULT_MAX_BYTES: MaxBytes = MaxBytes::mebibytes(25);

/// How many redirects within Slack's file host a fetch follows.
pub const MAX_REDIRECTS: usize = 5;
