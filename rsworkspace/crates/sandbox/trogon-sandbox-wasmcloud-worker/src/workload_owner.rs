use crate::constants::{ATTEMPT_ANNOTATION, LEASE_ANNOTATION, WORKER_ANNOTATION};
use crate::{WorkloadEntry, WorkloadOwnership};

/// The worker and lease attempt a workload belongs to. A workload is only ever touched by the
/// attempt that owns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkloadOwner {
    pub worker: String,
    pub lease: String,
    pub attempt: String,
}

impl WorkloadOwner {
    pub fn new(worker: impl Into<String>, lease: impl Into<String>, attempt: impl Into<String>) -> Self {
        Self {
            worker: worker.into(),
            lease: lease.into(),
            attempt: attempt.into(),
        }
    }

    /// The owner an entry's annotations name, when it carries all three.
    pub fn of(entry: &WorkloadEntry) -> Option<Self> {
        Some(Self {
            worker: entry.annotations.get(WORKER_ANNOTATION)?.clone(),
            lease: entry.annotations.get(LEASE_ANNOTATION)?.clone(),
            attempt: entry.annotations.get(ATTEMPT_ANNOTATION)?.clone(),
        })
    }

    pub fn owns(&self, entry: &WorkloadEntry) -> bool {
        match entry.ownership {
            WorkloadOwnership::ByConstruction => true,
            WorkloadOwnership::Annotations => Self::of(entry).as_ref() == Some(self),
        }
    }
}
