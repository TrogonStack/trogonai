use std::time::Duration;

/// How long one command waits on the host, which blocks the terminal.
pub(super) const FEATURE_DEADLINE: Duration = Duration::from_secs(60);

/// The completion bounds `trogonstack:trogonai-mcp/types` documents.
pub(super) const MAX_COMPLETION_VALUES: usize = 100;
pub(super) const MAX_COMPLETION_BYTES: usize = 64 * 1024;
pub(super) const MAX_COMPLETION_VALUE_BYTES: usize = 4 * 1024;
