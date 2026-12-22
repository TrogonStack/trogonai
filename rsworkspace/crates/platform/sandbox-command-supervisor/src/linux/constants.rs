use crate::constants::MAX_FRAME_BYTES;
use std::time::Duration;

pub(super) const QUEUED_DATA_LIMIT: usize = 128 * 1024;
pub(super) const QUEUED_CONTROL_LIMIT: usize = 2 * MAX_FRAME_BYTES;
pub(super) const CLEANUP_NOTICE: Duration = Duration::from_secs(10);
pub(super) const ACK_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const INIT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a family report keeps retrying delivery before the supervisor drains the family itself: short
/// enough that a guest cannot exploit a held-back report, long enough that transient output backpressure
/// drains instead of killing a healthy command.
pub(super) const FAMILY_REPORT_DELIVERY_ATTEMPTS: u32 = 50;
pub(super) const FAMILY_REPORT_DELIVERY_PAUSE: Duration = Duration::from_millis(1);
