use std::time::Duration;

/// How often the engine's epoch advances, and so how promptly a deadline or a
/// cancellation stops a program that is computing.
pub(super) const TICK: Duration = Duration::from_millis(10);

/// Memory the store may hold beyond the engine's own limit, for the engine's
/// code, stack and bookkeeping. The engine stops a program at its limit; this
/// only stops an engine that failed to.
pub(super) const STORE_HEADROOM_BYTES: usize = 16 << 20;
