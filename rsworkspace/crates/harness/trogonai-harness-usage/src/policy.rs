//! When usage is fetched, and what one fetch asks for.

use trogonai_harness_types::time::UnixMillis;

use crate::day::UtcDay;
use crate::report::Scope;

/// The least time before opening or the timer fetches again, after a fetch
mod constants;
pub use constants::{FLOOR_MS, LOCAL_MS, TIMER_MS};

/// What asks for a fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// The dashboard opening.
    Open,
    /// A refresh the person asked for.
    Manual,
    /// The periodic refresh while the dashboard is open.
    Timer,
}

/// What one process knows about its own fetches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FetchState {
    /// Whether a fetch is running.
    pub in_flight: bool,
    /// When the last fetch started.
    pub last_start: Option<UnixMillis>,
    /// When the last fetch failed.
    pub failed_at: Option<UnixMillis>,
}

/// Whether `n` ms have passed since `t`. A clock that reads earlier than `t`
/// was corrected backward, and waiting for it to catch up would hold every
/// fetch for as long as the correction, so that counts as passed.
fn since(t: Option<UnixMillis>, n: i64, now: UnixMillis) -> bool {
    t.is_none_or(|at| now < at || now.as_millis() - at.as_millis() >= n)
}

fn floor_clear(state: FetchState, now: UnixMillis) -> bool {
    !state.in_flight && since(state.last_start, FLOOR_MS, now) && since(state.failed_at, FLOOR_MS, now)
}

/// Whether `trigger` starts a fetch now; `open` is whether the dashboard is on
/// screen.
#[must_use]
pub fn due(trigger: Trigger, open: bool, state: FetchState, now: UnixMillis) -> bool {
    match trigger {
        Trigger::Open => floor_clear(state, now),
        Trigger::Manual => open && !state.in_flight,
        Trigger::Timer => {
            open && floor_clear(state, now) && state.last_start.is_some() && since(state.last_start, TIMER_MS, now)
        }
    }
}

/// Whether `trigger` reads the runtime's own record again now; `open` is whether the
/// dashboard is on screen.
#[must_use]
pub fn local_due(trigger: Trigger, open: bool, state: FetchState, now: UnixMillis) -> bool {
    match trigger {
        Trigger::Open => !state.in_flight,
        Trigger::Manual => open && !state.in_flight,
        Trigger::Timer => open && !state.in_flight && since(state.last_start, LOCAL_MS, now),
    }
}

/// The requests of one fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    /// Today.
    pub day: UtcDay,
    /// Whether the finished days of the week and month are read.
    pub finished: bool,
    /// Whether the budget is read.
    pub budget: bool,
}

/// A range of days, both ends included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayRange {
    /// The first day.
    pub first: UtcDay,
    /// The last day.
    pub last: UtcDay,
}

impl Plan {
    /// The finished days are read only when the cache lacks today's copy of
    /// them; a provider plan has neither finished days nor a budget.
    #[must_use]
    pub fn new(scope: Scope, cached_finished_day: Option<UtcDay>, now: UnixMillis) -> Self {
        let day = UtcDay::of(now);
        Self {
            day,
            finished: scope.reads_reports() && cached_finished_day != Some(day),
            budget: scope == Scope::Member,
        }
    }

    /// Today alone.
    #[must_use]
    pub const fn today_range(self) -> DayRange {
        DayRange {
            first: self.day,
            last: self.day,
        }
    }

    /// The six finished days before today.
    #[must_use]
    pub const fn week_range(self) -> DayRange {
        DayRange {
            first: self.day.plus(-6),
            last: self.day.plus(-1),
        }
    }

    /// The 1st of this month through yesterday, or `None` on the 1st.
    #[must_use]
    pub fn month_range(self) -> Option<DayRange> {
        let first = self.day.month_start();
        (first != self.day).then(|| DayRange {
            first,
            last: self.day.plus(-1),
        })
    }
}

#[cfg(test)]
mod tests;
