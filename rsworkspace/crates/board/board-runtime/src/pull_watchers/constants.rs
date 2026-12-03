pub(super) const STREAM: &str = "BOARD_PULL_WATCHERS";
pub(super) const PREFIX: &str = "board.v1.pull_watchers";
pub(super) const LEASE_MS: u64 = 5 * 60 * 1_000;
pub(super) const WAKE_RETRY_MS: u64 = 5_000;
pub(super) const MAX_TRIES: u8 = 5;
pub(super) const RETRIES: usize = 8;
