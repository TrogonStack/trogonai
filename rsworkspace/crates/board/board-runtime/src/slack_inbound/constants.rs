/// Legacy KV bucket that held one inbound Slack reply queue per Board.
pub(super) const LEGACY_BUCKET: &str = "board-slack-inbound";
/// Attempts to delete a drained legacy queue that keeps changing.
pub(super) const LEGACY_DRAIN_ATTEMPTS: usize = 8;
/// Most queue events one process manager pass reads.
pub(super) const SCAN_LIMIT: u64 = 1024;
/// Optimistic concurrency retries for one queue command.
pub(super) const CONFLICT_RETRIES: u32 = 10;
/// Actor recorded on commands the Board service issues for itself.
pub(super) const SERVICE_ACTOR: &str = "board-service";
/// Snapshots bucket key prefix of the process manager's stream cursor.
pub(super) const CURSOR_KEY_PREFIX: &str = "board.slack_inbound.cursor.v1";
/// Longest wait for the next queue event before a pass stops reading.
pub(super) const SCAN_IDLE: std::time::Duration = std::time::Duration::from_secs(2);
/// Legacy bucket key prefix of queue content the drain set aside.
pub(super) const QUARANTINE_KEY_PREFIX: &str = "quarantine";
