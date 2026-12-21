use serde::{Deserialize, Serialize};

/// Where a lease is in its lifecycle.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseStatus {
    Pending,
    Running,
    /// Frozen by a pause request. State is kept and the lease still counts against the tenant's
    /// active lease cap.
    Paused,
    /// A suspend request is under way and the worker has been or is being asked to suspend the
    /// sandbox.
    Suspending,
    /// Host resources are released and a durable artifact is kept. The lease takes no verbs until
    /// it is woken.
    Suspended,
    /// A wake request is under way. Moving from `Suspended` to `Waking` claims the wake.
    Waking,
    Cancelling,
    Released,
    Failed,
}

impl LeaseStatus {
    /// Whether the status is one a lease only reaches by stopping: its release started or finished, or its
    /// launch failed. Exhaustive, so a new status has to be placed here.
    pub const fn is_stopped(self) -> bool {
        match self {
            Self::Cancelling | Self::Released | Self::Failed => true,
            Self::Pending | Self::Running | Self::Paused | Self::Suspending | Self::Suspended | Self::Waking => false,
        }
    }
}
