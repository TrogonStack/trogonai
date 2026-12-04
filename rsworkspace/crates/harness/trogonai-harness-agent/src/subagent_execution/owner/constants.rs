/// How many finished children the owner remembers at once.
///
/// Reached only by eviction: the cache holds one entry per child that finished
/// and was not asked about, and a caller that asks takes the entry away.
pub const COMPLETION_CAPACITY: usize = 64;

/// How many times recovery will re-read the tree when the snapshot it read
/// says it was taken while the tree was changing underneath it.
///
/// Bounded because the retry is a courtesy, not a guarantee: a tree that keeps
/// moving is one recovery reports on as it found it rather than one it waits
/// out.
pub const MAX_RECOVERY_SNAPSHOT_RESTARTS: usize = 3;

pub(crate) const MAX_HISTORY_TURNS: usize = 8;
