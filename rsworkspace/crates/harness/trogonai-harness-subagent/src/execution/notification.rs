//! When each unit of work's reporting clock is next due, and what turns it.

use std::time::Duration;

use trogonai_harness_types::SessionId;
use trogonai_harness_types::time::UnixMillis;

use crate::communication_manager::{Error, PollOutcome};
use crate::name::OperationId;

mod constants;

pub use constants::NOTIFICATION_RETRY_DELAY;

/// Turns one unit of work's reporting clock.
///
/// The implementation that reaches the durable records needs a session host and a store to
/// reach them with; nothing in this module holds either, which is why the poller arrives as a
/// trait rather than being called directly.
#[async_trait::async_trait(?Send)]
pub trait NotificationPoller {
    /// Turns the clock once for one unit of work, as of `now_ms`.
    ///
    /// # Errors
    ///
    /// [`Error`] naming what the record, the lock or the reduction refused.
    async fn poll(&self, child_id: &SessionId, work_id: &OperationId, now_ms: UnixMillis)
    -> Result<PollOutcome, Error>;
}

/// One unit of work's place in the reporting clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationSchedule {
    /// Whose work it is.
    pub child_id: SessionId,
    /// Which unit of work reports.
    pub work_id: OperationId,
    /// When its next report is due.
    pub next_check_ms: UnixMillis,
}

/// A registration whose next report is due.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueNotification {
    /// Whose work it is.
    pub child_id: SessionId,
    /// Which unit of work is due to report.
    pub work_id: OperationId,
}

/// Every unit of work with a reporting clock running, and when each is next due.
///
/// One registration per child and work pair: registering the same pair again
/// moves its due time rather than adding a second entry, which is what keeps a
/// child that re-registers on every turn from being polled once per turn it has
/// ever taken.
#[derive(Debug, Default)]
pub struct NotificationSchedules {
    /// The registrations, in the order they were first made.
    schedules: Vec<NotificationSchedule>,
}

impl NotificationSchedules {
    /// A list nothing is registered with.
    #[must_use]
    pub const fn new() -> Self {
        Self { schedules: Vec::new() }
    }

    /// How many units of work are registered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.schedules.len()
    }

    /// Whether nothing is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.schedules.is_empty()
    }

    /// What is registered, for a caller reporting on the list rather than
    /// changing it.
    #[must_use]
    pub fn schedules(&self) -> &[NotificationSchedule] {
        &self.schedules
    }

    /// Registers one unit of work, or moves the due time of one already
    /// registered.
    pub fn register(&mut self, child_id: &SessionId, work_id: &OperationId, next_check_ms: UnixMillis) {
        if let Some(schedule) = self.find_mut(child_id, work_id) {
            schedule.next_check_ms = next_check_ms;
            return;
        }
        self.schedules.push(NotificationSchedule {
            child_id: child_id.clone(),
            work_id: work_id.clone(),
            next_check_ms,
        });
    }

    /// Brings every one of this child's registrations forward to `now_ms`,
    /// leaving alone any already due sooner.
    ///
    /// Answers whether anything moved.
    pub fn wake(&mut self, child_id: &SessionId, now_ms: UnixMillis) -> bool {
        let mut woken = false;
        for schedule in &mut self.schedules {
            if &schedule.child_id != child_id {
                continue;
            }
            schedule.next_check_ms = schedule.next_check_ms.min(now_ms);
            woken = true;
        }
        woken
    }

    /// Moves one registration's due time, if it is still registered.
    ///
    /// Answers whether it was.
    pub fn reschedule(&mut self, child_id: &SessionId, work_id: &OperationId, next_check_ms: UnixMillis) -> bool {
        match self.find_mut(child_id, work_id) {
            Some(schedule) => {
                schedule.next_check_ms = next_check_ms;
                true
            }
            None => false,
        }
    }

    /// Puts one registration off by [`NOTIFICATION_RETRY_DELAY`], for a report
    /// that failed in a way worth trying again.
    ///
    /// Answers whether the registration was still there to put off.
    pub fn retry(&mut self, child_id: &SessionId, work_id: &OperationId, now_ms: UnixMillis) -> bool {
        let retry_at_ms = now_ms
            .plus(NOTIFICATION_RETRY_DELAY)
            .unwrap_or(UnixMillis::new(i64::MAX));
        self.reschedule(child_id, work_id, retry_at_ms)
    }

    /// Stops reporting on one unit of work.
    ///
    /// Answers whether it was registered.
    pub fn remove_work(&mut self, child_id: &SessionId, work_id: &OperationId) -> bool {
        let before = self.schedules.len();
        self.schedules
            .retain(|schedule| &schedule.child_id != child_id || &schedule.work_id != work_id);
        before != self.schedules.len()
    }

    /// Stops reporting on everything one child has.
    ///
    /// Answers whether it had anything registered.
    pub fn remove_child(&mut self, child_id: &SessionId) -> bool {
        let before = self.schedules.len();
        self.schedules.retain(|schedule| &schedule.child_id != child_id);
        before != self.schedules.len()
    }

    /// Everything due to report as of `now_ms`.
    ///
    /// Named rather than borrowed so that polling one may change the list it
    /// came from.
    #[must_use]
    pub fn due(&self, now_ms: UnixMillis) -> Vec<DueNotification> {
        self.schedules
            .iter()
            .filter(|schedule| schedule.next_check_ms <= now_ms)
            .map(|schedule| DueNotification {
                child_id: schedule.child_id.clone(),
                work_id: schedule.work_id.clone(),
            })
            .collect()
    }

    /// When the soonest report is due, or `None` while nothing is registered.
    #[must_use]
    pub fn next_check_ms(&self) -> Option<UnixMillis> {
        self.schedules.iter().map(|schedule| schedule.next_check_ms).min()
    }

    /// The registration for one child and work pair.
    fn find_mut(&mut self, child_id: &SessionId, work_id: &OperationId) -> Option<&mut NotificationSchedule> {
        self.schedules
            .iter_mut()
            .find(|schedule| &schedule.child_id == child_id && &schedule.work_id == work_id)
    }
}

/// Whether a report that failed this way is worth another attempt.
///
/// Spelled out one refusal at a time rather than as a set, so that a new way for the
/// communication boundary to refuse has to be graded here before it compiles.
#[must_use]
pub const fn is_retryable_notification_poll_error(error: &Error) -> bool {
    match error {
        Error::LockBusy | Error::StoreUnavailable | Error::CommitIndeterminate => true,
        Error::SessionNotFound
        | Error::InvalidRequest
        | Error::LockUnsupported
        | Error::InvalidRecord
        | Error::CapacityExceeded
        | Error::StaleCursor
        | Error::ContextTooLarge
        | Error::OperationReplayExpired => false,
    }
}

#[cfg(test)]
mod tests;
