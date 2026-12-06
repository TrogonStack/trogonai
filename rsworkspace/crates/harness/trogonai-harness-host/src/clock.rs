//! Time, injected so replay and tests are deterministic.

use std::time::{Duration, SystemTime};

use trogonai_harness_types::CivilDate;

/// A source of wall-clock time.
pub trait Clock: Send + Sync {
    /// Current wall-clock time.
    fn now(&self) -> SystemTime;

    /// Monotonic elapsed time since host start, for measuring durations.
    fn elapsed(&self) -> Duration;
}

/// A way to wait.
///
/// Separate from [`Clock`] because reading the time and giving up the thread are different
/// capabilities: a replay host answers `now` from a recording and waits for nothing at all.
#[async_trait::async_trait]
pub trait Timer: Send + Sync {
    /// Waits at least this long before resolving.
    async fn sleep(&self, duration: Duration);
}

/// Today's date in UTC.
///
/// UTC rather than local time because the model is told one date and asked to reason about
/// deadlines and changelogs with it, and a zone offset it was not told about is worse than a
/// zone it can convert from.
#[must_use]
pub fn today_utc(clock: &dyn Clock) -> CivilDate {
    let now = clock.now();
    let millis = match now.duration_since(std::time::UNIX_EPOCH) {
        Ok(since) => i64::try_from(since.as_millis()).unwrap_or(i64::MAX),
        Err(before) => i64::try_from(before.duration().as_millis()).map_or(i64::MIN, |millis| -millis),
    };
    CivilDate::from_unix_millis(millis)
}

#[cfg(test)]
mod tests;
