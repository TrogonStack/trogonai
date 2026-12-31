use board_domain::{
    task::{Lease, TaskEventCase},
    thread::{ActorProfile, ThreadEvent},
};
use chrono::{DateTime, Utc};
use trogonai_board_threads_proto::threads::{TaskStatusCase, v1::Task};

/// Who last claimed a task, with the profile it last wrote with on this thread.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskWorker {
    pub id: String,
    pub profile: Option<ActorProfile>,
    pub is_workload: Option<bool>,
}

/// When a task was created, started and last changed state, from the times its events were recorded.
#[derive(Clone, Debug)]
pub struct TaskTimeline {
    pub created_at_ms: u64,
    /// First claim since the task was created or last reopened.
    pub started_at_ms: Option<u64>,
    /// Outlives the lease, so a finished task still names its worker.
    pub worker: Option<TaskWorker>,
    changed_at_ms: u64,
    phase: Phase,
    lease_expires_at_ms: Option<u64>,
    just_expired: bool,
}

/// A new epoch is a new claim, even when no event recorded the end of the one before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Phase {
    status: &'static str,
    epoch: Option<u64>,
}

fn lease(task: &Task) -> Option<&Lease> {
    match task.status().case() {
        Some(TaskStatusCase::Claimed(claimed)) => claimed.lease.as_option(),
        _ => None,
    }
}

impl Phase {
    fn of(task: &Task) -> Self {
        Self {
            status: task.status().as_str(),
            epoch: lease(task).map(|lease| lease.epoch),
        }
    }
}

fn millis(at: DateTime<Utc>) -> u64 {
    u64::try_from(at.timestamp_millis()).unwrap_or(0)
}

impl TaskTimeline {
    pub(super) fn created(task: &Task, at: DateTime<Utc>) -> Self {
        Self {
            created_at_ms: millis(at),
            started_at_ms: None,
            worker: None,
            changed_at_ms: millis(at),
            phase: Phase::of(task),
            lease_expires_at_ms: lease(task).map(|lease| lease.expires_at_ms),
            just_expired: false,
        }
    }

    pub(super) fn observe(&mut self, event: &ThreadEvent, task: &Task, at: DateTime<Utc>) {
        let at_ms = millis(at);
        let change = event
            .change()
            .and_then(|change| change.task_event())
            .and_then(|event| event.case());
        let phase = Phase::of(task);
        if phase != self.phase {
            self.changed_at_ms = match change {
                // The claim ended when its lease did. The event only records that someone noticed.
                Some(TaskEventCase::Expired(_)) => self
                    .lease_expires_at_ms
                    .map_or(at_ms, |expires_at_ms| expires_at_ms.min(at_ms)),
                // Written with the expiry, which readers already saw as ready.
                Some(TaskEventCase::Ready(_)) if self.just_expired => self.changed_at_ms,
                _ => at_ms,
            };
        }
        self.just_expired = matches!(change, Some(TaskEventCase::Expired(_)));
        self.phase = phase;
        self.lease_expires_at_ms = lease(task).map(|lease| lease.expires_at_ms);
        match change {
            Some(TaskEventCase::Claimed(claimed)) => {
                self.started_at_ms.get_or_insert(at_ms);
                if let Some(lease) = claimed.lease.as_option() {
                    self.worker = Some(TaskWorker {
                        id: lease.holder.clone(),
                        profile: None,
                        is_workload: (lease.holder == event.actor)
                            .then_some(event.actor_is_workload)
                            .flatten()
                            .or(task.lease_is_workload),
                    });
                }
            }
            Some(TaskEventCase::Reopened(_)) => self.started_at_ms = None,
            _ => {}
        }
    }

    /// When the task entered the state [`board_domain::task::TaskExt::queue_state_at`] reports at `now_ms`. That state
    /// leaves `claimed` when the lease expires, before any event says so.
    pub fn state_changed_at_ms(&self, now_ms: u64) -> u64 {
        self.lease_expires_at_ms
            .filter(|expires_at_ms| *expires_at_ms <= now_ms)
            .unwrap_or(self.changed_at_ms)
    }
}
