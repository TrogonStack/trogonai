use std::time::Duration;

/// How many times a server is restarted before it is given up on.
pub(super) const RESTART_LIMIT: u32 = 3;

/// A server that stayed up this long has its failure count forgotten.
pub(super) const STABLE_AFTER: Duration = Duration::from_secs(60);

/// The JSON-RPC codes a server answers a pull with when the document moved
/// under it; the answer is "ask again", not "nothing is wrong".
pub(super) const CONTENT_MODIFIED: i64 = -32801;

pub(super) const SERVER_CANCELLED: i64 = -32802;
