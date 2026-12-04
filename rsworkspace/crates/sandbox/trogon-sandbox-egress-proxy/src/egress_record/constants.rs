use std::time::Duration;

/// Records without a credential published per lease in each window; the rest are counted, not sent.
pub const DEFAULT_MAX_RECORDS_PER_WINDOW: u32 = 100;

pub const DEFAULT_RECORD_WINDOW: Duration = Duration::from_secs(10);
