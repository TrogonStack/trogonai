//! A moment on the monotonic clock that a request may not run past.

use std::time::Duration;

use trogonai_harness_host::Clock;

/// A moment on the monotonic clock that a request may not run past.
///
/// Making it a type rather than a duration is what stops a budget and a moment from being mixed
/// up: only one of the two means anything on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Deadline(Duration);

impl Deadline {
    /// The moment `budget` from now.
    #[must_use]
    pub fn after(clock: &dyn Clock, budget: Duration) -> Self {
        Self(clock.elapsed().saturating_add(budget))
    }

    /// The moment at a known elapsed reading.
    #[must_use]
    pub const fn at(elapsed: Duration) -> Self {
        Self(elapsed)
    }

    /// The moment an operation deadline in milliseconds names.
    ///
    /// An operation whose deadline has gone negative is already up, and is
    /// read as the moment the clock started rather than as a moment far in the
    /// future the sign would otherwise fold round to.
    #[must_use]
    pub fn at_millis(deadline_ms: i64) -> Self {
        Self(Duration::from_millis(u64::try_from(deadline_ms).unwrap_or(0)))
    }

    /// The elapsed reading this deadline is up at.
    #[must_use]
    pub const fn elapsed(self) -> Duration {
        self.0
    }

    /// The deadline for one request: `timeout` from now, or whatever the
    /// operation around it has left, whichever runs out first.
    #[must_use]
    pub fn for_request(clock: &dyn Clock, timeout: Duration, operation: Option<Self>) -> Self {
        Self::earlier_of(operation, Self::after(clock, timeout))
    }

    /// Whichever of a deadline that may not have been asked for and one that
    /// always applies runs out first.
    #[must_use]
    pub fn earlier_of(requested: Option<Self>, fallback: Self) -> Self {
        match requested {
            Some(requested) if requested < fallback => requested,
            _ => fallback,
        }
    }

    /// Whether the moment has passed.
    #[must_use]
    pub fn expired(self, clock: &dyn Clock) -> bool {
        clock.elapsed() >= self.0
    }

    /// How much of the deadline is left, which is nothing once it has passed.
    #[must_use]
    pub fn remaining(self, clock: &dyn Clock) -> Duration {
        self.0.saturating_sub(clock.elapsed())
    }
}

#[cfg(test)]
mod tests;
