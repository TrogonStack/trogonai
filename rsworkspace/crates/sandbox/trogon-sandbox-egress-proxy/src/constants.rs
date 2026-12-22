use std::time::Duration;

/// How long a lease proxy may take to serve, not counting the time it waits for a CPU.
pub const READY_TIMEOUT: Duration = Duration::from_secs(10);
/// The most a lease proxy may take to serve, however long it waits for a CPU.
pub const READY_CEILING: Duration = Duration::from_secs(60);

/// The idle gap between requests that a kept-alive connection advertises.
pub const KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(5);

/// Bounds how many bytes are buffered while attempting to sniff a ClientHello,
/// so non-TLS or adversarial input cannot force unbounded buffering.
pub const MAX_SNIFF_BYTES: usize = 16 * 1024;

/// Bounds how long sniffing waits for more bytes before giving up and treating
/// the connection as having no determinable SNI.
pub const SNIFF_TIMEOUT: Duration = Duration::from_millis(500);

/// The largest decider reply, or held verdict, the proxy reads.
pub const MAX_REPLY_FRAME: usize = 1 << 20;

pub(crate) const TLS_DEFAULT_PORT: u16 = 443;

pub(crate) const MAX_HEAD_BYTES: usize = 64 * 1024;

pub(crate) const MAX_CHUNK_LINE_BYTES: usize = 1024;

pub(crate) const MAX_TRAILER_BYTES: usize = 8 * 1024;

pub(crate) const READ_CHUNK_BYTES: usize = 8192;
