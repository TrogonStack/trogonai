use trogon_sandbox_contract::LeaseAttemptIdentity;

use crate::WorkloadOwner;

/// A workload whose delete remains unconfirmed.
#[derive(Debug, Clone)]
pub(crate) struct StuckWorkload {
    pub(crate) identity: Option<LeaseAttemptIdentity>,
    pub(crate) owner: WorkloadOwner,
    pub(crate) ambiguous_start: bool,
}
