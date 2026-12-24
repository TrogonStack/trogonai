/// Maximum live runs retained before admission refuses new work.
pub const MAX_LIVE_ENTRIES: usize = 64;

/// Maximum terminal summaries retained after live authority is discarded.
pub const MAX_TOMBSTONES: usize = 32;

/// Ordinary calls initially observe for this long before returning as running.
///
/// Long enough for a typical test suite to finish in one call. At 30 s, 23 of
/// 786 runs on the sealed real-repo suite came back running, every one a test
/// run, and each cost the model one more call to wait for it; all of them had
/// finished by 97 s (#2505). A server or watcher that never exits still returns
/// as running, after this wait, unless the call asks for a shorter one.
pub const DEFAULT_YIELD_TIME_MS: u32 = 120_000;

/// Interactive waits return periodically so cancellation and UI updates remain responsive.
pub const DEFAULT_WAIT_CEILING_MS: u32 = 5_000;

/// Bounds a requested wait so process observation remains interruptible.
pub const MAX_WAIT_CEILING_MS: u32 = 300_000;
