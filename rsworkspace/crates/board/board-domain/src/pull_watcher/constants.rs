pub(super) const LEASE_MS: u64 = 5 * 60 * 1_000;
pub(super) const WAKE_RETRY_MS: u64 = 5_000;
pub(super) const MAX_TRIES: u8 = 5;
pub(super) const RETRY_BASE_MS: u64 = 1_000;
pub(super) const RETRY_MAX_MS: u64 = 30_000;
pub(super) const SNAPSHOT_TYPE: &str = "trogonai.board.pull_watchers.State";
