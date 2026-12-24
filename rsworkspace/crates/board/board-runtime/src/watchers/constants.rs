use std::time::Duration;

/// Every Board event that can register or revoke a watcher, across boards.
pub(super) const BOARD_EVENTS: &str = "trogonai.board.v1.events.*.board.*";
pub(super) const DEAD_LETTER_STREAM: &str = "BOARD_WATCHER_DLQ";
pub(super) const DEAD_LETTER_PREFIX: &str = "trogonai.board.v1.watchers.dlq";
pub(super) const DEAD_LETTER_RETRIES: u32 = 8;
/// How long a worker holds a delivery before another worker may take it over. Longer than the
/// HTTP egress timeout, so a worker still sending is never taken over.
pub(super) const ATTEMPT_LEASE: Duration = Duration::from_secs(60);
