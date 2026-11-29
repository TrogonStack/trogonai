use std::time::Duration;

/// How long the runtime waits before the first retry of a failed gateway request.
pub const RETRY_BASE_DELAY: Duration = Duration::from_millis(150);

/// How many times a request is attempted before the runtime gives up on it.
///
/// Three, counting the first: enough for a connection reset and a gateway that
/// was restarting, and few enough that a person waiting on a turn is told it
/// failed while they are still waiting.
pub const DEFAULT_ATTEMPT_LIMIT: usize = 3;

/// The longest a `retry-after` header can hold the runtime back.
///
/// A header asking for longer is honoured up to this, never ignored: a wait the runtime
/// cannot represent is the longest wait there is, not no wait at all.
pub const RETRY_AFTER_MAX: Duration = Duration::from_secs(5);

/// How long opening a connection may take before the attempt is given up on.
pub const CONNECTION_SETUP_TIMEOUT: Duration = Duration::from_secs(30);

/// How long an agent stream may go without bytes once the head has arrived.
///
/// The gateway sends no heartbeat while a model thinks, so silence is
/// ambiguous for every model. Classifying patience from a model name kills new
/// long-thinking models before their first event.
pub const AGENT_STREAM_STALL_TIMEOUT: Duration = Duration::from_secs(600);

/// How far apart the two clocks may drift before it counts as the machine
/// having slept.
pub const SUSPEND_GAP_TOLERANCE: Duration = Duration::from_millis(100);

/// Epoch values at or above this are milliseconds rather than seconds.
///
/// `10^11` seconds is past the year 5000 and `10^11` milliseconds is early
/// 1973, so no real reset time is ambiguous between the two readings.
pub(super) const EPOCH_MILLIS_THRESHOLD: u64 = 100_000_000_000;
