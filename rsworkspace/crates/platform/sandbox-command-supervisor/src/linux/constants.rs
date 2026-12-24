use crate::constants::MAX_FRAME_BYTES;
use std::time::Duration;

pub(super) const QUEUED_DATA_LIMIT: usize = 128 * 1024;
pub(super) const QUEUED_CONTROL_LIMIT: usize = 2 * MAX_FRAME_BYTES;
pub(super) const CLEANUP_NOTICE: Duration = Duration::from_secs(10);
pub(super) const ACK_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const INIT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a family report keeps retrying delivery before the supervisor drains the family itself. The
/// output that can sit ahead of it in the writer's FIFO is bounded: past `QUEUED_DATA_LIMIT` the writer
/// truncates further output instead of queueing it, and nothing new is queued while this synchronous retry
/// runs. A holder that reads its stream drains that bounded backlog in milliseconds, so this budget covers
/// ordinary output backpressure many times over; a report still unwritten after it means the holder stopped
/// reading, and failing closed into a drain is the only safe answer.
pub(super) const FAMILY_REPORT_DELIVERY_ATTEMPTS: u32 = 500;
pub(super) const FAMILY_REPORT_DELIVERY_PAUSE: Duration = Duration::from_millis(1);
