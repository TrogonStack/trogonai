//! Whether an operation in flight should still be running.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::SystemTime;

use trogonai_harness_host::Clock;

use crate::contract::DEFAULT_ELICITATION_TIMEOUT_MS;

/// Why an operation is or is not still running.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CancellationState {
    /// Nothing has asked it to stop.
    #[default]
    Active,
    /// The caller gave up.
    CallerCancelled,
    /// The runtime that owns the connection was retired.
    RuntimeRetired,
    /// Both happened.
    CallerCancelledAndRuntimeRetired,
}

impl CancellationState {
    /// Reports whether anything at all has asked the operation to stop.
    #[must_use]
    pub const fn cancelled(self) -> bool {
        !matches!(self, Self::Active)
    }
}

/// Reads the two signals into the state they add up to.
#[must_use]
pub const fn cancellation_state(caller_cancelled: bool, runtime_retired: bool) -> CancellationState {
    match (caller_cancelled, runtime_retired) {
        (true, true) => CancellationState::CallerCancelledAndRuntimeRetired,
        (true, false) => CancellationState::CallerCancelled,
        (false, true) => CancellationState::RuntimeRetired,
        (false, false) => CancellationState::Active,
    }
}

/// The two flags an operation watches, each owned by somebody else.
///
/// A flag that is absent is not a flag that is set: an operation with no caller
/// to give up on it is not thereby cancelled.
#[derive(Clone, Copy, Debug, Default)]
pub struct CancellationSources<'operation> {
    /// The caller's give-up flag.
    pub caller: Option<&'operation AtomicBool>,
    /// The runtime's retirement flag.
    pub runtime: Option<&'operation AtomicBool>,
}

impl CancellationSources<'_> {
    /// Reads both flags into the state they add up to.
    ///
    /// Neither flag is written, ever. They belong to their owners, and an
    /// operation that cleared the one it was watching would be deciding on
    /// somebody else's behalf that the cancellation had been dealt with.
    #[must_use]
    pub fn state(&self) -> CancellationState {
        cancellation_state(is_set(self.caller), is_set(self.runtime))
    }

    /// Reports whether either flag has been set.
    #[must_use]
    pub fn cancelled(&self) -> bool {
        self.state().cancelled()
    }
}

fn is_set(flag: Option<&AtomicBool>) -> bool {
    flag.is_some_and(|flag| flag.load(Ordering::Acquire))
}

/// Why an operation that was running is not running any more.
///
/// Cancelled and timed out are kept apart because they are different things to
/// tell somebody: one of them somebody chose.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum OperationHaltedError {
    /// Somebody asked it to stop.
    #[error("the operation was cancelled")]
    Cancelled(
        /// Who asked.
        CancellationState,
    ),
    /// Its deadline passed.
    #[error("the operation ran past its deadline")]
    TimedOut,
}

/// The name this error type had before error types carried the `Error` suffix.
pub type OperationHalted = OperationHaltedError;

/// The two reasons an operation in flight has to stop, read together.
///
/// The caller's give-up flag and the runtime's retirement flag are one half of
/// it; the deadline is the other. Both halves belong to somebody else, so this
/// only ever reads them.
#[derive(Clone, Copy, Debug)]
pub struct OperationControl<'operation> {
    /// The flags that say somebody gave up.
    pub sources: CancellationSources<'operation>,
    /// The moment past which the operation is out of time.
    pub deadline_ms: i64,
}

impl<'operation> OperationControl<'operation> {
    /// Watches a caller's give-up flag against a deadline.
    #[must_use]
    pub const fn until(deadline_ms: i64, caller: Option<&'operation AtomicBool>) -> Self {
        Self {
            sources: CancellationSources { caller, runtime: None },
            deadline_ms,
        }
    }

    /// Reports whether the operation may still continue at `now_ms`.
    ///
    /// Cancellation is read before the clock, so an operation somebody gave up
    /// on is reported as cancelled even when its deadline had also passed.
    pub fn check(&self, now_ms: i64) -> Result<(), OperationHaltedError> {
        let state = self.sources.state();
        if state.cancelled() {
            return Err(OperationHaltedError::Cancelled(state));
        }
        if now_ms >= self.deadline_ms {
            return Err(OperationHaltedError::TimedOut);
        }
        Ok(())
    }
}

/// The deadline an operation is running against, movable while it runs.
///
/// The deadline is atomic because it is moved by whoever pauses the operation
/// while the operation itself is checking it.
#[derive(Debug)]
pub struct DeadlineGate {
    deadline_ms: AtomicI64,
}

impl DeadlineGate {
    /// Opens a gate that expires at `deadline_ms`.
    #[must_use]
    pub const fn init(deadline_ms: i64) -> Self {
        Self {
            deadline_ms: AtomicI64::new(deadline_ms),
        }
    }

    /// Pushes the deadline out to a fixed moment.
    ///
    /// Used while an operation is waiting on somebody: the clock should not run
    /// out on a question nobody has answered yet.
    pub fn pause_until(&self, deadline_ms: i64) {
        self.deadline_ms.store(deadline_ms, Ordering::Release);
    }

    /// Restarts the clock, giving the operation one whole fresh budget.
    ///
    /// A resumed operation gets the full timeout rather than whatever was left
    /// when it paused, because the time spent waiting was not time it spent
    /// failing to make progress.
    pub fn resume_at(&self, now_ms: i64, timeout_ms: u32) {
        self.deadline_ms
            .store(resumed_deadline_ms(now_ms, timeout_ms), Ordering::Release);
    }

    /// Reports whether the deadline has passed.
    #[must_use]
    pub fn expired(&self, now_ms: i64) -> bool {
        now_ms >= self.current_deadline_ms()
    }

    /// The moment the gate currently expires at.
    #[must_use]
    pub fn current_deadline_ms(&self) -> i64 {
        self.deadline_ms.load(Ordering::Acquire)
    }
}

fn resumed_deadline_ms(now_ms: i64, timeout_ms: u32) -> i64 {
    now_ms.checked_add(i64::from(timeout_ms)).unwrap_or(i64::MAX)
}

/// How long this process has been awake, as an unsigned millisecond count.
///
/// A [`Duration`] cannot be negative, so only the upper bound can saturate here.
#[must_use]
pub fn monotonic_millis(clock: &dyn Clock) -> u64 {
    u64::try_from(clock.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// A wall-clock or awake instant as a signed millisecond count.
#[must_use]
pub fn timestamp_millis(at: SystemTime) -> i64 {
    match at.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_millis()).unwrap_or(i64::MAX),
        Err(before) => {
            let millis = before.duration().as_millis();
            -i64::try_from(millis).unwrap_or(i64::MAX)
        }
    }
}

/// How long this process has been awake, as a signed millisecond count.
#[must_use]
pub fn awake_millis(clock: &dyn Clock) -> i64 {
    i64::try_from(clock.elapsed().as_millis()).unwrap_or(i64::MAX)
}

/// When an elicitation waiting on a person should give up.
///
/// Same budget as [`crate::server_runtime::connection::elicitation_deadline_ms`]:
/// the contract default from now, independent of which server asked.
#[must_use]
pub fn elicitation_deadline_ms(clock: &dyn Clock) -> i64 {
    awake_millis(clock).saturating_add(i64::from(DEFAULT_ELICITATION_TIMEOUT_MS))
}

#[cfg(test)]
mod tests;
