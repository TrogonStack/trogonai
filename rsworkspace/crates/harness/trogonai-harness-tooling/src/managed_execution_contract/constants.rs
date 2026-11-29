/// Maximum live runs retained before admission refuses new work.
pub const MAX_LIVE_ENTRIES: usize = 64;

/// Maximum terminal summaries retained after live authority is discarded.
pub const MAX_TOMBSTONES: usize = 32;

/// Ordinary calls initially observe for this long before returning as running.
pub const DEFAULT_YIELD_TIME_MS: u32 = 30_000;

/// Bounds initial observation so callers cannot turn yielding into an unbounded wait.
pub const MAX_YIELD_TIME_MS: u32 = 30_000;

/// Interactive waits return periodically so cancellation and UI updates remain responsive.
pub const DEFAULT_WAIT_CEILING_MS: u32 = 5_000;

/// Bounds a requested wait so process observation remains interruptible.
pub const MAX_WAIT_CEILING_MS: u32 = 300_000;
