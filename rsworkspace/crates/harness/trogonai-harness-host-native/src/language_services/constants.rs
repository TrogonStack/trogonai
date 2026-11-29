use std::time::Duration;

/// How often the engine's epoch advances, and so how promptly a deadline stops
/// a guest that is computing rather than waiting.
pub(super) const TICK: Duration = Duration::from_millis(10);

/// Memory the instance may hold. The client keeps every open document and its
/// diagnostics; this is far above that and far below hurting the machine.
pub(super) const MEMORY_BYTES: usize = 256 * 1024 * 1024;

/// How long `open` and telling the client about a change may run.
pub(super) const SHORT_OPERATION: Duration = Duration::from_secs(10);

/// What a diagnostics or navigation request is allowed beyond its own
/// deadline, so the client's own timeout, not the engine's, is what normally
/// ends it.
pub(super) const DIAGNOSTICS_SLACK: Duration = Duration::from_secs(2);

/// How long shutting down may take before the thread is left to finish alone.
pub(super) const SHUTDOWN_WAIT: Duration = Duration::from_secs(3);
