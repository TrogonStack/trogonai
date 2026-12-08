use std::time::Duration;

pub(super) const DEAD_LETTER_STREAM: &str = "BOARD_WATCHER_DLQ";
pub(super) const DEAD_LETTER_PREFIX: &str = "trogonai.board.v1.watchers.dlq";
pub(super) const DEAD_LETTER_RETRIES: u32 = 8;
/// How long a worker holds a delivery before another worker may take it over. Longer than the
/// HTTP egress timeout, so a worker still sending is never taken over.
pub(super) const ATTEMPT_LEASE: Duration = Duration::from_secs(60);
/// The KV bucket that held watcher delivery state before the reactor stream. Read only.
pub(super) const LEGACY_STATE_BUCKET: &str = "board-watcher-state";
