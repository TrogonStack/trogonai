/// Prefix shared by every board event subject the deletion process manager writes.
pub(super) const EVENTS_SCOPE: &str = "trogonai.board.v1.events";
/// Event type that fences a thread or artifact subject of a deleted issue.
pub(super) const FENCE_TYPE: &str = "issue.deletion_fence";
/// Process manager event recorded before any fence is written.
pub(super) const STARTED_TYPE: &str = "issue.deletion_started";
/// Process manager event recorded after the thread subject is fenced.
pub(super) const THREAD_FENCED_TYPE: &str = "issue.deletion_thread_fenced";
/// Process manager event recorded after the artifact subject is fenced.
pub(super) const ARTIFACTS_FENCED_TYPE: &str = "issue.deletion_artifacts_fenced";
/// Process manager event that completes the deletion; also the legacy marker type.
pub(super) const COMPLETED_TYPE: &str = "issue.deleted";
/// Subject families a deletion stream id may address.
pub(super) const FAMILIES: [&str; 3] = ["thread", "artifacts", "issue_deleted"];
/// Conflict retries for one process manager step.
pub(super) const STEP_RETRIES: u32 = 10;
