//! The reporting timer running under one unit of work.
//!
//! Everything here is a decision about a stored snapshot and a clock reading
//! handed in. Nothing schedules anything or asks a model for anything: the owner
//! that called [`WorkNotification::poll`] does that, with whatever it answered.

use std::num::NonZeroU32;

use trogonai_harness_types::UnixMillis;

use crate::lifecycle::State;
use crate::name::{OperationId, SubagentName};
use crate::notification::{NotificationPolicy, StopCondition};

use super::delivery::TerminalState;
use super::ledger::MutationError;

/// What polling a reporting timer decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PollDecision {
    /// Nothing is due.
    None,
    /// A report is due, standing for this many ticks of the clock.
    Emit(NonZeroU32),
    /// The run of reports has ended.
    Stop,
}

/// The reporting timer captured for one unit of work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkNotification {
    /// The unit of work this reports on.
    pub work_id: OperationId,
    /// What was asked for.
    pub policy: NotificationPolicy,
    /// When the work started.
    pub started_at_ms: UnixMillis,
    /// When the next report is due, while reports are still running.
    pub next_due_ms: Option<UnixMillis>,
    /// Whether the run of reports has ended.
    pub stopped: bool,
}

impl WorkNotification {
    /// What this timer says should happen now.
    ///
    /// # Errors
    ///
    /// [`MutationError::InvalidNotification`] when the stored policy names a
    /// span no clock could hold: a duration that does not fit a moment, a
    /// deadline past the end of time, or a report interval of zero. A policy
    /// that went through [`NotificationPolicy::validated`] cannot be any of
    /// those, so this only fires on a record written by something else.
    pub fn poll(&mut self, state: State, now_ms: UnixMillis) -> Result<PollDecision, MutationError> {
        if self.stopped {
            return Ok(PollDecision::None);
        }
        if TerminalState::of(state).is_some() && self.policy.stops_on(StopCondition::Terminal) {
            self.halt();
            return Ok(PollDecision::Stop);
        }
        if let Some(duration) = self.policy.report_duration_ms {
            let deadline = self.deadline(duration)?;
            if now_ms.as_millis() >= deadline && self.policy.stops_on(StopCondition::DurationElapsed) {
                self.halt();
                return Ok(PollDecision::Stop);
            }
        }
        let Some(due) = self.next_due_ms else {
            return Ok(PollDecision::None);
        };
        if now_ms < due {
            return Ok(PollDecision::None);
        }
        let interval = self
            .policy
            .report_interval_ms
            .filter(|interval| *interval != 0)
            .ok_or(MutationError::InvalidNotification)?;
        let elapsed = now_ms
            .as_millis()
            .checked_sub(due.as_millis())
            .and_then(|elapsed| u64::try_from(elapsed).ok())
            .ok_or(MutationError::InvalidNotification)?;
        let ticks_u64 = elapsed / interval + 1;
        let ticks = NonZeroU32::new(u32::try_from(ticks_u64).unwrap_or(u32::MAX))
            .expect("a tick count of at least one is never zero");
        let advance = ticks_u64
            .checked_mul(interval)
            .and_then(|advance| i64::try_from(advance).ok())
            .ok_or(MutationError::InvalidNotification)?;
        self.next_due_ms = due.as_millis().checked_add(advance).map(UnixMillis::new);
        if self.next_due_ms.is_none() {
            self.stopped = true;
        }
        Ok(PollDecision::Emit(ticks))
    }

    /// When this timer next needs looking at, while it still does.
    ///
    /// The duration running out can come before the next report is due, and both
    /// are moments the record has to be woken for, so the caller is told the
    /// earlier of the two.
    ///
    /// # Errors
    ///
    /// [`MutationError::InvalidNotification`] for the same unholdable spans
    /// [`Self::poll`] refuses.
    pub fn next_check(&self) -> Result<Option<UnixMillis>, MutationError> {
        if self.stopped {
            return Ok(None);
        }
        let Some(next_check) = self.next_due_ms else {
            return Ok(None);
        };
        let Some(duration) = self.policy.report_duration_ms else {
            return Ok(Some(next_check));
        };
        if !self.policy.stops_on(StopCondition::DurationElapsed) {
            return Ok(Some(next_check));
        }
        let deadline = self.deadline(duration)?;
        Ok(Some(UnixMillis::new(next_check.as_millis().min(deadline))))
    }

    /// Ends the run of reports because the child stopped.
    ///
    /// Separate from the terminal delivery itself: the delivery says what
    /// happened, and this says the reports about it are over. Answers whether
    /// anything about the stored record changed.
    pub fn apply_terminal_stop(&mut self, state: State) -> bool {
        if TerminalState::of(state).is_none() || !self.policy.stops_on(StopCondition::Terminal) || self.stopped {
            return false;
        }
        self.halt();
        true
    }

    /// Ends the run of reports, whatever the reason.
    ///
    /// Answers whether anything about the stored record changed.
    pub fn stop(&mut self) -> bool {
        if self.stopped {
            return false;
        }
        self.halt();
        true
    }

    /// Whether this timer was told to report that milestone.
    #[must_use]
    pub fn declares(&self, name: &SubagentName) -> bool {
        self.policy.milestones.contains(name)
    }

    /// The timer this policy asks for, started now.
    ///
    /// # Errors
    ///
    /// [`MutationError::InvalidNotification`] when the policy names a report
    /// interval that does not fit a moment, or one whose first report would
    /// fall past the end of time.
    pub(super) fn starting(
        work_id: OperationId,
        policy: NotificationPolicy,
        started_at_ms: UnixMillis,
    ) -> Result<Self, MutationError> {
        let mut notification = Self {
            work_id,
            policy,
            started_at_ms,
            next_due_ms: None,
            stopped: false,
        };
        if let Some(interval) = notification.policy.report_interval_ms {
            notification.next_due_ms = Some(UnixMillis::new(notification.deadline(interval)?));
        }
        Ok(notification)
    }

    fn halt(&mut self) {
        self.stopped = true;
        self.next_due_ms = None;
    }

    fn deadline(&self, duration: u64) -> Result<i64, MutationError> {
        i64::try_from(duration)
            .ok()
            .and_then(|duration| self.started_at_ms.as_millis().checked_add(duration))
            .ok_or(MutationError::InvalidNotification)
    }
}
