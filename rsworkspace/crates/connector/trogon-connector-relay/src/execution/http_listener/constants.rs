use std::time::Duration;

pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

pub const DEFAULT_MAX_CONNECTIONS: usize = 64;

pub(super) const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_millis(50);

pub(super) const REQUEST_LINE_OVERHEAD: usize = 48;

pub(super) const CHUNK_WIRE_MULTIPLIER: usize = 6;

pub(super) const CHUNK_WIRE_OVERHEAD: usize = 1024;

pub(super) const RESPONSE_HEAD_SLACK: usize = 256;
