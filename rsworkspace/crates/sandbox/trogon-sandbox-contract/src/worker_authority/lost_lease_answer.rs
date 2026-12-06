use serde::{Deserialize, Serialize};

use crate::{LeaseAttemptIdentity, LostLeaseOutcome};

/// What the broker did with one attempt a worker reported lost.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct LostLeaseAnswer {
    /// The attempt exactly as the worker reported it.
    pub identity: LeaseAttemptIdentity,
    pub outcome: LostLeaseOutcome,
}
