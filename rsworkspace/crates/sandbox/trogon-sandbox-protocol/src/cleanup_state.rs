use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::{CancelIntent, LeaseAttemptIdentity, ProviderLease, TenantId};

use crate::AttemptPhase;

/// The durable record of one dispatch attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupState {
    /// The lease, provider and target the attempt belongs to.
    pub identity: LeaseAttemptIdentity,
    /// Whether the backend allocation was ever started, so a teardown has something to undo.
    pub allocation_started: bool,
    /// What the backend returned, until the teardown clears it.
    pub receipt: Option<ProviderLease>,
    /// Where the attempt stands.
    pub phase: AttemptPhase,
    /// Whether the cleanup keeps or destroys the lease's data.
    #[serde(default)]
    pub intent: CancelIntent,
    /// Whether the backend teardown finished.
    #[serde(default)]
    pub backend_cleaned: bool,
    /// The tenant the attempt was dispatched for, or the one a cleanup that preceded its dispatch was signed for.
    /// A cleanup signed for another tenant is refused before it can change the attempt.
    #[serde(default)]
    pub tenant: Option<TenantId>,
}

impl CleanupState {
    /// Whether a restarted worker may adopt the backend resource of this attempt: a started allocation that is ready
    /// and not torn down. Any other unfinished attempt is left to the cleanup its row queues.
    pub fn adoptable(&self) -> bool {
        self.allocation_started && self.phase == AttemptPhase::Ready && !self.backend_cleaned
    }
}
