use super::*;

/// What a child's pointer file starts with.
pub(super) const LOOKUP_MAGIC: &[u8] = b"TROGONAIRELL01";

/// The pointer-file layout written before storage epochs were recorded.
pub(super) const LEGACY_LOOKUP_SCHEMA_VERSION: u32 = 1;

/// The pointer-file layout the runtime writes.
pub(super) const LOOKUP_SCHEMA_VERSION: u32 = 2;

/// What the lock a writer of the index holds is called.
pub(super) const LOCK_FILE: &str = "subagent-relationship-index.lock";

/// How long a writer waits for that lock before giving up.
pub(super) const LOCK_DEADLINE: Duration = Duration::from_millis(2000);

/// The most bytes the runtime reads back from a child's pointer file.
pub(super) const MAX_LOOKUP_BYTES: usize = 1024;

/// The most slots one call reads before answering with what it has.
///
/// A parent may have far more children than a caller wants to wait for, and a
/// walk that reads everything is a walk that stalls a turn. Callers spend this
/// budget across nested walks, which is why it is public.
pub const MAX_CANDIDATE_READS: usize = 128;
