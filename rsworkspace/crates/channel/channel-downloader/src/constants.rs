/// How many messages are settled at once. Each holds at most one file in
/// memory at a time, so this also bounds what the downloads hold together. The
/// rest of what the consumer has handed over waits, marked in progress
/// meanwhile.
pub const CONCURRENT_DOWNLOADS: usize = 4;

/// How long the first retry of a failed fetch, or of a file in a chat the
/// bridge may yet open, waits. Doubling over the consumer's deliveries, it
/// gives a platform that is having a bad minute over a minute, and a reader
/// still hears of the failure while it can matter.
pub const RETRY_PAUSE: std::time::Duration = std::time::Duration::from_secs(5);

/// How long one platform request may take, a file's download included. A
/// fetch holds a slot and keeps its message marked in progress, so nothing
/// else would end one that stalls.
pub const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// The variable that overrides a downloader's largest file.
pub const MAX_BYTES_VAR: &str = "CHANNEL_MEDIA_MAX_BYTES";
