use std::sync::Arc;

use async_nats::jetstream;
use trogon_sandbox_contract::{
    LeaseAttemptIdentity, LeaseId, ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload,
    ProviderKind, ProviderLease, SandboxId, TenantId, WorkerId,
};
use trogon_sandbox_protocol::subjects::evidence_subject;
use trogon_sandbox_protocol::{AttemptLedger, AuthorityConfig, AuthorityGuard, AuthorityOracle, with_lifecycle};

use crate::{VercelDispatchError, VercelProviderError, VercelWorkerProvider};

impl VercelWorkerProvider {
    /// Keeps targeted dispatches in `ledger`, so a repeat of an attempt gets its first receipt and a cleanup is
    /// confirmed only once the sandbox is gone. Binds the provider to the ledger's worker id.
    pub fn configure_dispatch_ledger(&self, ledger: Arc<AttemptLedger>) -> Result<(), VercelDispatchError> {
        self.bind_worker(ledger.worker_id())?;
        self.ledger
            .set(ledger)
            .map_err(|_| VercelDispatchError::AlreadyConfigured)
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

    /// Leases the sandbox a targeted dispatch names, once per attempt. A repeat gets the first receipt, and an
    /// attempt that was cleaned up is refused. `lifecycle` is where the lease's lifecycle events go, if anywhere.
    ///
    /// The sandbox is named after the attempt, and that name is recorded as the receipt once the request passes its
    /// checks and before Vercel is asked for the sandbox. A cleanup can then always name the sandbox to delete: after a
    /// failed create, and after a crash in the middle of one.
    pub async fn lease_dispatch(
        &self,
        dispatch: &ProviderDispatchPayload,
        lifecycle: Option<&jetstream::Context>,
    ) -> Result<ProviderLease, VercelDispatchError> {
        let ledger = self.dispatch_ledger().ok_or(VercelDispatchError::NotConfigured)?;
        let target = dispatch.target.clone().ok_or(VercelDispatchError::Untargeted)?;
        if &target.worker_id != ledger.worker_id() {
            return Err(VercelDispatchError::TargetMismatch);
        }
        let identity = LeaseAttemptIdentity {
            lease_id: dispatch.lease_id.clone(),
            provider: ProviderKind::Vercel,
            target,
        };
        // An attempt id and a Vercel sandbox name share one alphabet and length limit: 1 to 128 ASCII letters,
        // digits, `-` and `_`.
        let name = identity.target.attempt_id.as_str();
        let allocate = || async {
            let planned = ProviderLease {
                epoch: identity.target.epoch,
                sandbox_id: SandboxId::new(name).map_err(VercelProviderError::from)?,
                evidence_subject: evidence_subject(&dispatch.lease_id),
                worker_id: None,
                attempt_id: None,
            };
            let record = || async {
                ledger
                    .record_backend_receipt(&identity, planned)
                    .await
                    .map_err(VercelDispatchError::from)
            };
            let mut lease = self
                .launch_named(&dispatch.request, &dispatch.lease_id, Some(name), record)
                .await?;
            lease.epoch = identity.target.epoch;
            Ok::<_, VercelDispatchError>(lease)
        };
        ledger
            .dispatch(&identity, &dispatch.request.tenant, || async {
                match lifecycle {
                    Some(js) => with_lifecycle(&dispatch.lease_id, js, allocate()).await,
                    None => allocate().await,
                }
            })
            .await
    }

    /// Deletes the sandbox a targeted cleanup names and records the result. The sandbox is found by the attempt's
    /// receipt, so a cleanup still works after a restart lost the worker's own record of the lease.
    /// `tenant` is the tenant the cleanup was signed for; the ledger refuses one signed for another tenant.
    pub async fn cleanup_dispatch(
        &self,
        request: &ProviderCleanupRequest,
        tenant: Option<&TenantId>,
    ) -> ProviderCleanupResponse {
        let failed = |error: VercelDispatchError| ProviderCleanupResponse::Failed {
            identity: request.identity.clone(),
            message: error.to_string(),
        };
        let Some(ledger) = self.dispatch_ledger() else {
            return failed(VercelDispatchError::NotConfigured);
        };
        if request.identity.provider != ProviderKind::Vercel || &request.identity.target.worker_id != ledger.worker_id()
        {
            return failed(VercelDispatchError::TargetMismatch);
        }
        ledger
            .cleanup(request, tenant, |state| async move {
                if state.backend_cleaned {
                    return Ok(());
                }
                // The receipt is recorded before Vercel is called, so an attempt without one never reached Vercel.
                let Some(receipt) = state.receipt else {
                    return Ok(());
                };
                self.release_exact(&state.identity.lease_id, receipt.sandbox_id.as_str())
                    .await
            })
            .await
    }

    /// Deletes the sandbox `name` for `lease_id` and drops the lease if this worker still holds it. A sandbox that is
    /// already gone counts as deleted.
    async fn release_exact(&self, lease_id: &LeaseId, name: &str) -> Result<(), VercelDispatchError> {
        let gate = self.lease_gate(lease_id);
        let _held = gate.lock().await;
        let held = self
            .active
            .lock()
            .await
            .get(lease_id.as_str())
            .map(|lease| lease.name.clone());
        if held.as_deref().is_some_and(|held| held != name) {
            return Err(VercelDispatchError::ForeignSandbox);
        }
        self.api.delete_sandbox(name).await?;
        if held.is_some() {
            self.active.lock().await.remove(lease_id.as_str());
            self.exec.forget_lease(lease_id.as_str()).await;
        }
        Ok(())
    }
}
