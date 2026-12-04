//! When a monitor says something, and how long it goes on saying it.
//!
//! What is left of that half after the monitor subsystem went away upstream:
//! the two schedules a repeated probe authority carries
//! ([`crate::authority::RepeatedProbeAuthority`]), which a grant persisted by
//! an older build can still name, so both keep their wire shapes.

use std::num::{NonZeroU32, NonZeroU64};

use serde::{Deserialize, Serialize};

use crate::shell::PollSchedule;

/// When a monitor says something.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "NotifyScheduleWire", into = "NotifyScheduleWire")]
pub enum NotifySchedule {
    /// Whenever the condition holds.
    OnMatch,
    /// Whenever the answer changes.
    OnStateChange,
    /// When the child ends.
    OnExit,
    /// Every time it looks.
    EveryCheck,
    /// Every so many times it looks.
    EveryNChecks(NonZeroU32),
    /// On a clock of its own.
    Interval(PollSchedule),
}

/// How long a monitor goes on looking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "MonitorLifetimeWire", into = "MonitorLifetimeWire")]
pub enum MonitorLifetime {
    /// Until the condition holds once.
    UntilMatch,
    /// Until the session ends.
    UntilSessionEnd,
    /// For this long, in milliseconds.
    DurationMs(NonZeroU64),
}

/// When a monitor says something, as it is written down.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum NotifyScheduleWire {
    OnMatch {},
    OnStateChange {},
    OnExit {},
    EveryCheck {},
    EveryNChecks(NonZeroU32),
    Interval(PollSchedule),
}

impl From<NotifyScheduleWire> for NotifySchedule {
    fn from(wire: NotifyScheduleWire) -> Self {
        match wire {
            NotifyScheduleWire::OnMatch {} => Self::OnMatch,
            NotifyScheduleWire::OnStateChange {} => Self::OnStateChange,
            NotifyScheduleWire::OnExit {} => Self::OnExit,
            NotifyScheduleWire::EveryCheck {} => Self::EveryCheck,
            NotifyScheduleWire::EveryNChecks(count) => Self::EveryNChecks(count),
            NotifyScheduleWire::Interval(schedule) => Self::Interval(schedule),
        }
    }
}

impl From<NotifySchedule> for NotifyScheduleWire {
    fn from(schedule: NotifySchedule) -> Self {
        match schedule {
            NotifySchedule::OnMatch => Self::OnMatch {},
            NotifySchedule::OnStateChange => Self::OnStateChange {},
            NotifySchedule::OnExit => Self::OnExit {},
            NotifySchedule::EveryCheck => Self::EveryCheck {},
            NotifySchedule::EveryNChecks(count) => Self::EveryNChecks(count),
            NotifySchedule::Interval(schedule) => Self::Interval(schedule),
        }
    }
}

/// How long a monitor goes on looking, as it is written down.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MonitorLifetimeWire {
    UntilMatch {},
    UntilSessionEnd {},
    DurationMs(NonZeroU64),
}

impl From<MonitorLifetimeWire> for MonitorLifetime {
    fn from(wire: MonitorLifetimeWire) -> Self {
        match wire {
            MonitorLifetimeWire::UntilMatch {} => Self::UntilMatch,
            MonitorLifetimeWire::UntilSessionEnd {} => Self::UntilSessionEnd,
            MonitorLifetimeWire::DurationMs(duration) => Self::DurationMs(duration),
        }
    }
}

impl From<MonitorLifetime> for MonitorLifetimeWire {
    fn from(lifetime: MonitorLifetime) -> Self {
        match lifetime {
            MonitorLifetime::UntilMatch => Self::UntilMatch {},
            MonitorLifetime::UntilSessionEnd => Self::UntilSessionEnd {},
            MonitorLifetime::DurationMs(duration) => Self::DurationMs(duration),
        }
    }
}

#[cfg(test)]
mod tests;
