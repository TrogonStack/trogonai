pub(super) const STAGED_THREAD_EVENT: &str = "task.batch_thread_event";
pub(super) const ACCEPTED: &str = "task.batch_accepted";
pub(super) const CREATED: &str = "task.batch_created";

pub(super) const RESERVATIONS_STARTED: &str = "task.batch_reservations_started";
pub(super) const RESERVATIONS_CANCELLED: &str = "task.batch_reservations_cancelled";
pub(super) const ADMISSION_TIMEOUT_MS: u64 = 30_000;
pub(super) const READY: &str = "task.batch_thread_ready";
pub(super) const CHUNK: &str = "task.batch_item_plan_chunk_recorded";
pub(super) const CHUNK_BYTES: usize = 500 * 1024;
