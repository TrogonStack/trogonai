/// Bytes kept per stream; the rest is dropped and flagged as truncated.
pub const STREAM_CAP_BYTES: usize = 4 * 1024 * 1024;

/// How long `take` waits for the guest's streams to close, in nanoseconds.
pub const DRAIN_TIMEOUT_NS: u64 = 5_000_000_000;

/// Bytes requested per read from a guest stream.
pub const READ_CHUNK_BYTES: usize = 8192;

/// The runner's invocation token. Removed from the environment the guest sees. Matches the runner
/// crate's `TOKEN_ENV`.
pub const TOKEN_ENV: &str = "TROGON_RUN_TOKEN";
