use std::time::Duration;

pub(super) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

/// What the lock beside the ledger is called.
pub const USAGE_LOCK_FILE: &str = "usage.lock";

/// How long to keep trying for that lock before giving up.
pub const LOCK_DEADLINE_MS: u64 = 2000;

/// The most the ledger file may weigh.
pub const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;

/// The most one record may weigh.
pub const MAX_RECORD_BYTES: usize = 16 * 1024;

/// The most records the ledger may hold.
pub const MAX_RECORDS: usize = 200_000;

/// The weight past which an append also considers compacting.
pub const COMPACTION_THRESHOLD_BYTES: u64 = 8 * 1024 * 1024;

/// How long a record is kept before it may be compacted away.
pub const RETENTION_MS: i64 = 35 * 24 * 60 * 60 * 1000;

/// Hard bound on incident records kept in the ledger file.
pub const MAX_FILE_INCIDENTS: usize = 4096;

/// Suffix bytes ending at the indexed boundary, used to detect a foreign
/// replace that kept or grew the file length.
pub(super) const TAIL_SAMPLE_BYTES: usize = 32;

pub(super) const TRACE_SCOPE: &str = "session";

/// How long to wait for another process to be finished with the ledger.
pub const LOCK_DEADLINE: Duration = Duration::from_millis(LOCK_DEADLINE_MS);

/// How much of the end of the file is looked at while hunting the last newline.
pub(super) const TAIL_WINDOW_BYTES: usize = 8 * 1024;
