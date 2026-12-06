use std::sync::Arc;

use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{LeaseId, LeaseRequest, SandboxId};
use trogon_sandbox_protocol::LifecycleEmitter;

use crate::WorkloadOwner;

/// Everything one run of a lease attempt needs, fixed before its first side effect.
pub(crate) struct Attempt {
    pub(crate) request: LeaseRequest,
    pub(crate) deadline: tokio::time::Instant,
    pub(crate) reservation: Arc<()>,
    pub(crate) identity: trogon_sandbox_contract::LeaseAttemptIdentity,
    pub(crate) lease_id: LeaseId,
    pub(crate) attempt_id: String,
    /// The workload name, also the sandbox id the ledger records.
    pub(crate) name: String,
    pub(crate) owner: WorkloadOwner,
    pub(crate) sandbox_id: SandboxId,
    pub(crate) emitter: Arc<dyn LifecycleEmitter>,
    pub(crate) cancel: CancellationToken,
}
