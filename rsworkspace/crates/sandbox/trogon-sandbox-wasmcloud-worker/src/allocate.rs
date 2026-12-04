use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{oneshot, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{LeaseAttemptIdentity, ProviderLease, SandboxId};
use trogon_sandbox_protocol::subjects::evidence_subject;
use trogon_sandbox_protocol::{AttemptLedgerError, AttemptPhase};
use uuid::Uuid;

use crate::active_lease::ActiveLease;
use crate::attempt::Attempt;
use crate::provider_state::ProviderState;
use crate::{WasmcloudLeaseError, WorkloadName, WorkloadOwner};

type AllocationReply = oneshot::Sender<Result<ProviderLease, WasmcloudLeaseError>>;

impl ProviderState {
    /// The drive task owns cleanup even when its caller drops the dispatch future.
    pub(crate) async fn allocate(
        self: &Arc<Self>,
        request: &trogon_sandbox_contract::LeaseRequest,
        identity: &LeaseAttemptIdentity,
    ) -> Result<ProviderLease, WasmcloudLeaseError> {
        let deadline = Instant::now() + Duration::from_secs(request.ttl_seconds.into());
        let lease_id = &identity.lease_id;
        let attempt_id = identity.target.attempt_id.as_str().to_owned();
        let name = WorkloadName::for_attempt(lease_id.as_str(), &attempt_id).to_string();
        let sandbox_id = SandboxId::new(name.clone())?;
        let receipt = ProviderLease {
            sandbox_id: sandbox_id.clone(),
            evidence_subject: evidence_subject(lease_id),
            worker_id: Some(self.ledger.worker_id().clone()),
            attempt_id: Some(identity.target.attempt_id.clone()),
            epoch: identity.target.epoch,
        };
        let mut admission = self.admission.lock().await;
        admission.maintenance.retain(|_, permit| permit.strong_count() > 0);
        if admission.closed {
            return Err(WasmcloudLeaseError::ShuttingDown);
        }
        let states = self.ledger.try_states().await?;
        if admission.maintenance.contains_key(&name)
            || states
                .iter()
                .any(|state| state.identity == *identity && state.phase == AttemptPhase::CleanupRequested)
        {
            return Err(AttemptLedgerError::CancelledDuringAllocation.into());
        }
        if admission.active.keys().any(|current| current.lease_id == *lease_id)
            || states.iter().any(|state| {
                state.identity.lease_id == *lease_id
                    && state.identity != *identity
                    && state.receipt.is_some()
                    && !state.backend_cleaned
            })
        {
            return Err(WasmcloudLeaseError::StillRetained);
        }
        let max = self.config.max_concurrent_leases;
        if self.occupied_slots(&mut admission, &states).await >= max as usize {
            return Err(WasmcloudLeaseError::AtCapacity { max });
        }
        self.ports.host.register_workload(&self.config.namespace, &name)?;
        self.ledger.record_backend_receipt(identity, receipt.clone()).await?;
        let (finished, watching) = watch::channel(false);
        let cancel = CancellationToken::new();
        let (resource, completion) = self
            .scope
            .track(lease_id.clone(), format!("wasmcloud-{}", Uuid::new_v4()))?;
        let held = Arc::new(ActiveLease {
            resource,
            completion,
            cancel: cancel.clone(),
            finished: watching,
        });
        let reservation = Arc::new(());
        admission
            .reservations
            .insert(identity.clone(), Arc::downgrade(&reservation));
        admission.active.insert(identity.clone(), Arc::clone(&held));
        let attempt = Attempt {
            request: request.clone(),
            deadline,
            reservation,
            identity: identity.clone(),
            lease_id: lease_id.clone(),
            attempt_id: attempt_id.clone(),
            owner: WorkloadOwner::new(self.ledger.worker_id().as_str(), lease_id.as_str(), attempt_id),
            name,
            sandbox_id,
            emitter: (self.emitters)(lease_id),
            cancel,
        };
        let (reply, receive) = oneshot::channel();
        tokio::spawn(Arc::clone(self).drive(held, attempt, receipt, finished, reply));
        drop(admission);
        receive.await.unwrap_or(Err(WasmcloudLeaseError::TaskEnded))
    }

    async fn drive(
        self: Arc<Self>,
        held: Arc<ActiveLease>,
        attempt: Attempt,
        receipt: ProviderLease,
        finished: watch::Sender<bool>,
        mut reply: AllocationReply,
    ) {
        let result = {
            let running = self.run_attempt(&attempt);
            tokio::pin!(running);
            tokio::select! {
                result = &mut running => result,
                () = reply.closed() => {
                    held.cancel.cancel();
                    running.await
                }
            }
        };
        let identity = attempt.identity.clone();
        drop(attempt);
        held.completion.confirm();
        self.admission.lock().await.active.remove(&identity);
        let _ = finished.send(true);
        let _ = reply.send(result.map(|()| receipt));
    }
}
