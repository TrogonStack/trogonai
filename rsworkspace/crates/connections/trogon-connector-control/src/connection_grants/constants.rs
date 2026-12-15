/// Upper bound on events read from one grant stream.
pub const DEFAULT_MAX_GRANT_EVENTS: u64 = 1024;

pub(super) const MAX_SLACK_TEAM_ID_LEN: usize = 128;

/// Longest lifetime of a workload-held grant between issuance and expiry.
pub const FILE_IMPORT_GRANT_MAX_LIFETIME_SECONDS: i64 = 300;
