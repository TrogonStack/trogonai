use std::sync::Arc;

use trogon_sandbox_contract::{
    LeaseAttemptIdentity, LeaseId, ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload,
    ProviderKind, ProviderLease, SandboxId, TenantId, WorkerId,
};
use trogon_sandbox_protocol::{AttemptLedger, AuthorityConfig, AuthorityGuard, AuthorityOracle, LifecycleEmitter};

use crate::constants::ATTEMPT_TAG;
use crate::{AttemptLabel, ModalApiError, ModalDispatchError, ModalProvider};

impl ModalProvider {
    /// Keeps targeted dispatches in `ledger`, so a repeat of an attempt gets its first receipt and a cleanup is
    /// confirmed only once the sandbox is gone. Binds the provider to the ledger's worker id.
    pub fn configure_dispatch_ledger(&self, ledger: Arc<AttemptLedger>) -> Result<(), ModalDispatchError> {
        self.bind_worker(ledger.worker_id())?;
        self.ledger
            .set(ledger)
            .map_err(|_| ModalDispatchError::AlreadyConfigured)
    }

    /// The authority guard for this provider as `worker_id`. With a dispatch ledger it also reports the attempts the
    /// ledger queued for cleanup, so the broker ends the leases a restart lost.
    pub fn authority_guard(
        self: &Arc<Self>,
        config: AuthorityConfig,
        worker_id: WorkerId,
        oracle: Arc<dyn AuthorityOracle>,
    ) -> AuthorityGuard {
        let guard = AuthorityGuard::new(config, worker_id, oracle, self.clone());
        match self.dispatch_ledger() {
            Some(ledger) => guard.with_loss_ledger(Arc::clone(ledger)),
            None => guard,
        }
    }

    /// The ledger targeted dispatches are kept in, when the worker keeps one.
    pub fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        self.ledger.get()
    }

    /// Leases the sandbox a targeted dispatch names, once per attempt, reporting the allocation to `emitter`. A
    /// repeat gets the first receipt, and an attempt that was cleaned up is refused.
    ///
    /// The sandbox is created tagged and named for its attempt, so a cleanup finds it even when the allocation failed
    /// or the worker stopped before recording the receipt.
    pub async fn lease_dispatch(
        &self,
        emitter: &dyn LifecycleEmitter,
        dispatch: &ProviderDispatchPayload,
    ) -> Result<ProviderLease, ModalDispatchError> {
        let ledger = self.dispatch_ledger().ok_or(ModalDispatchError::NotConfigured)?;
        let target = dispatch.target.clone().ok_or(ModalDispatchError::Untargeted)?;
        if &target.worker_id != ledger.worker_id() {
            return Err(ModalDispatchError::TargetMismatch);
        }
        let label = AttemptLabel::new(&target.worker_id, &target.attempt_id);
        let identity = LeaseAttemptIdentity {
            lease_id: dispatch.lease_id.clone(),
            provider: ProviderKind::Modal,
            target,
        };
        ledger
            .dispatch(&identity, &dispatch.request.tenant, || async {
                let mut lease = self.launch(emitter, dispatch, Some(&label)).await?;
                lease.epoch = identity.target.epoch;
                Ok::<_, ModalDispatchError>(lease)
            })
            .await
    }

    /// Ends the sandbox a targeted cleanup names and records the result. The receipt names the sandbox, and an attempt
    /// that has none is found by its tag, so a cleanup still works after a failed allocation or a restart.
    /// `tenant` is the tenant the cleanup was signed for; the ledger refuses one signed for another tenant.
    pub async fn cleanup_dispatch(
        &self,
        request: &ProviderCleanupRequest,
        tenant: Option<&TenantId>,
    ) -> ProviderCleanupResponse {
        let failed = |error: ModalDispatchError| ProviderCleanupResponse::Failed {
            identity: request.identity.clone(),
            message: error.to_string(),
        };
        let Some(ledger) = self.dispatch_ledger() else {
            return failed(ModalDispatchError::NotConfigured);
        };
        if request.identity.provider != ProviderKind::Modal || &request.identity.target.worker_id != ledger.worker_id()
        {
            return failed(ModalDispatchError::TargetMismatch);
        }
        ledger
            .cleanup(request, tenant, |state| async move {
                if state.backend_cleaned {
                    return Ok(());
                }
                let lease = &state.identity.lease_id;
                let gate = self.lease_gate(lease);
                let _held = gate.lock().await;
                match state.receipt {
                    Some(receipt) => self.release_exact(lease, &receipt.sandbox_id).await,
                    None => {
                        let target = &state.identity.target;
                        let label = AttemptLabel::new(&target.worker_id, &target.attempt_id);
                        self.release_unrecorded(&label).await
                    }
                }
            })
            .await
    }

    /// Ends `sandbox` for `lease_id`, with the lease gate held. A sandbox this worker still holds is ended as a cancel
    /// ends it, read-write volume push included; one it lost track of is terminated outright. A sandbox that is already
    /// gone counts as ended.
    async fn release_exact(&self, lease_id: &LeaseId, sandbox: &SandboxId) -> Result<(), ModalDispatchError> {
        let held = self
            .active
            .lock()
            .await
            .get(lease_id)
            .map(|held| held.sandbox_id.clone());
        match held {
            Some(held) if &held != sandbox => Err(ModalDispatchError::ForeignSandbox),
            Some(_) => Ok(self.cancel_locked(lease_id).await?),
            None => terminated(self.api.terminate(sandbox).await),
        }
    }

    /// Ends every unfinished sandbox tagged for an attempt whose allocation recorded no receipt, with the lease gate
    /// held.
    async fn release_unrecorded(&self, label: &AttemptLabel) -> Result<(), ModalDispatchError> {
        let found = self
            .api
            .find_tagged(
                &self.config.app_name,
                self.config.environment.as_deref(),
                ATTEMPT_TAG,
                label.tag(),
            )
            .await?;
        for sandbox in found {
            terminated(self.api.terminate(&sandbox).await)?;
        }
        Ok(())
    }
}

/// A terminate that found no sandbox still ended it.
fn terminated(result: Result<(), ModalApiError>) -> Result<(), ModalDispatchError> {
    match result {
        Ok(()) | Err(ModalApiError::SandboxNotFound(_)) => Ok(()),
        Err(error) => Err(error.into()),
    }
}
