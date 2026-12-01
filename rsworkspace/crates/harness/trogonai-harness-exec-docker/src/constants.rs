use std::time::Duration;

/// Label used to identify resources belonging to one trogonai execution owner.
pub const OWNER_LABEL: &str = "org.trogonstack.trogonai.execution-owner";
pub(crate) const ATTEMPT_LABEL: &str = "org.trogonstack.trogonai.execution-attempt";
/// Commands cannot retain more output than this, even if a caller asks for more.
pub const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
/// A missing caller deadline never means an unbounded isolated process.
pub const MAX_RUN_TIME: Duration = Duration::from_secs(300);
