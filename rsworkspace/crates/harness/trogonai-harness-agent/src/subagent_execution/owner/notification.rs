//! What an owner does with its children's reporting clocks.
//!
//! `nextNotificationCheckLocked` loses its suffix. It named a promise the
//! caller made to the owner's mutex before calling, and in Rust the receiver
//! makes that promise instead.

use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_subagent::communication_manager::{Error, PollOutcome};
use trogonai_harness_subagent::execution::notification::{DueNotification, is_retryable_notification_poll_error};
use trogonai_harness_subagent::execution::recovery::NotificationPollReport;
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::time::UnixMillis;

use super::Owner;

impl Owner<'_> {
    /// Turns every reporting clock that is due, and grades what each said.
    ///
    /// Answers an empty report while no poller is installed, which is how an
    /// owner with reporting turned off keeps an empty list.
    ///
    /// Nothing here asks for the list to be re-read. The pass that reads the
    /// list is the one that called this, so it sees for itself what a report of
    /// any work at all means.
    pub async fn poll_notifications(&mut self, now_ms: UnixMillis) -> NotificationPollReport {
        let mut report = NotificationPollReport::default();
        let Some(poller) = self.notification_poller else {
            return report;
        };
        if self.closed {
            return report;
        }

        report.registered = self.notification_schedules.len();
        let due = self.notification_schedules.due(now_ms);
        for notification in due {
            report.due += 1;
            let outcome = poller.poll(&notification.child_id, &notification.work_id, now_ms).await;
            match outcome {
                Err(error) => self.grade_failed_poll(&mut report, &notification, now_ms, &error),
                Ok(PollOutcome::Inactive | PollOutcome::Stopped) => {
                    report.stopped += 1;
                    self.remove_notification_schedules(&notification.child_id, Some(&notification.work_id));
                }
                Ok(PollOutcome::Pending(next_check_ms)) => {
                    self.update_notification_schedule(&notification.child_id, &notification.work_id, next_check_ms);
                }
                Ok(PollOutcome::Emitted { next_check_ms, .. }) => {
                    report.emitted += 1;
                    match next_check_ms {
                        Some(next_check_ms) => {
                            self.update_notification_schedule(
                                &notification.child_id,
                                &notification.work_id,
                                next_check_ms,
                            );
                        }
                        None => {
                            report.stopped += 1;
                            self.remove_notification_schedules(&notification.child_id, Some(&notification.work_id));
                        }
                    }
                }
            }
        }
        report
    }

    /// Starts reporting on one unit of work, or moves when its next report is
    /// due.
    ///
    /// Work with no next report is not registered, and neither is anything at
    /// all while no poller is installed. Answers whether the list moved.
    pub fn register_notification_schedule(
        &mut self,
        child_id: &SessionId,
        work_id: &OperationId,
        next_check_ms: Option<UnixMillis>,
    ) -> bool {
        let Some(next_check_ms) = next_check_ms else {
            return false;
        };
        if self.notification_poller.is_none() {
            return false;
        }
        self.notification_schedules.register(child_id, work_id, next_check_ms);
        true
    }

    /// Brings every one of this child's reports forward to now.
    ///
    /// Answers whether the child had any.
    pub fn wake_notification_schedules(&mut self, child_id: &SessionId, now_ms: UnixMillis) -> bool {
        self.notification_schedules.wake(child_id, now_ms)
    }

    /// Ends this child's run of reports for good, in its record and here.
    ///
    /// A record that would not take the ending is left registered and brought
    /// forward instead, so the next pass tries again rather than losing the
    /// child's reports to a busy lock. Answers whether the list moved, either
    /// way.
    pub async fn stop_notification_policies(
        &mut self,
        host: &SessionHost<'_>,
        child_id: &SessionId,
        now_ms: UnixMillis,
    ) -> bool {
        if self.persistence.stop_notifications(host, child_id).await.is_err() {
            return self.wake_notification_schedules(child_id, now_ms);
        }
        self.remove_notification_schedules(child_id, None)
    }

    /// Moves when one unit of work's next report is due.
    ///
    /// Answers whether that work was registered.
    pub fn update_notification_schedule(
        &mut self,
        child_id: &SessionId,
        work_id: &OperationId,
        next_check_ms: UnixMillis,
    ) -> bool {
        self.notification_schedules.reschedule(child_id, work_id, next_check_ms)
    }

    /// Puts one unit of work off by the retry delay, after a report that failed
    /// in a way worth trying again.
    ///
    /// Answers whether that work was registered.
    pub fn retry_notification_schedule(
        &mut self,
        child_id: &SessionId,
        work_id: &OperationId,
        now_ms: UnixMillis,
    ) -> bool {
        self.notification_schedules.retry(child_id, work_id, now_ms)
    }

    /// Stops reporting on one unit of work, or on everything a child has.
    ///
    /// Answers whether anything was registered to stop.
    pub fn remove_notification_schedules(&mut self, child_id: &SessionId, work_id: Option<&OperationId>) -> bool {
        match work_id {
            Some(work_id) => self.notification_schedules.remove_work(child_id, work_id),
            None => self.notification_schedules.remove_child(child_id),
        }
    }

    /// When the soonest report is due, which is how long the loop may sleep.
    #[must_use]
    pub fn next_notification_check(&self) -> Option<UnixMillis> {
        self.notification_schedules.next_check_ms()
    }

    /// Grades a report that did not go out, and either defers it or stops it.
    fn grade_failed_poll(
        &mut self,
        report: &mut NotificationPollReport,
        notification: &DueNotification,
        now_ms: UnixMillis,
        error: &Error,
    ) {
        if is_retryable_notification_poll_error(error) {
            report.retryable_failures += 1;
            self.retry_notification_schedule(&notification.child_id, &notification.work_id, now_ms);
        } else {
            report.stopped += 1;
            self.remove_notification_schedules(&notification.child_id, Some(&notification.work_id));
        }
    }
}
