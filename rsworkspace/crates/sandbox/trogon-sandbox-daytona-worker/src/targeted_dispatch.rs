use std::sync::Arc;

use trogon_sandbox_contract::{
    LeaseAttemptIdentity, LeaseId, ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload,
    ProviderKind, ProviderLease, SandboxPhase,
};
use trogon_sandbox_protocol::{AttemptLedger, run_phase, with_lifecycle};

use crate::owner_labels::owner_labels;
use crate::{DaytonaDispatchError, DaytonaProviderError, DaytonaWorkerProvider};

impl DaytonaWorkerProvider {
    /// Keeps targeted dispatches in `ledger`, so a repeat of an attempt gets its first receipt and a cleanup is
    /// confirmed only once the sandbox is gone. Binds the provider to the ledger's worker id.
    pub fn configure_dispatch_ledger(&self, ledger: Arc<AttemptLedger>) -> Result<(), DaytonaDispatchError> {
        self.bind_worker(ledger.worker_id())?;
        self.ledger
            .set(ledger)
            .map_err(|_| DaytonaDispatchError::AlreadyConfigured)
    }

    /// Leases the sandbox a targeted dispatch names, once per attempt. A repeat gets the first receipt, and an
    /// attempt that was cleaned up is refused. The lease's lifecycle events go where the provider publishes them.
    pub async fn lease_dispatch(
        &self,
        dispatch: &ProviderDispatchPayload,
    ) -> Result<ProviderLease, DaytonaDispatchError> {
        let ledger = self.dispatch_ledger().ok_or(DaytonaDispatchError::NotConfigured)?;
        let target = dispatch.target.clone().ok_or(DaytonaDispatchError::Untargeted)?;
        if &target.worker_id != ledger.worker_id() {
            return Err(DaytonaDispatchError::TargetMismatch);
        }
        let identity = LeaseAttemptIdentity {
            lease_id: dispatch.lease_id.clone(),
            provider: ProviderKind::Daytona,
            target,
        };
        let allocate = || async {
            let mut lease = self
                .launch(&dispatch.request, &dispatch.lease_id, Some(&identity.target.attempt_id))
                .await?;
            lease.epoch = identity.target.epoch;
            Ok::<_, DaytonaProviderError>(lease)
        };
        ledger
            .dispatch(&identity, &dispatch.request.tenant, || async {
                let launched = match &self.lifecycle {
                    Some(js) => with_lifecycle(&dispatch.lease_id, js, allocate()).await,
                    None => allocate().await,
                };
                Ok::<_, DaytonaDispatchError>(launched?)
            })
            .await
    }

    /// Deletes the sandbox a targeted cleanup names, with the native snapshots it still owns, and records the result.
    /// The sandbox is found by the attempt's receipt, so a cleanup still works after a restart lost the worker's own
    /// record of the lease. An attempt without a receipt is found by its labels instead.
    /// `tenant` is the tenant the cleanup was signed for, if any; the ledger refuses one signed for another tenant.
    pub async fn cleanup_dispatch(
        &self,
        request: &ProviderCleanupRequest,
        tenant: Option<&trogon_sandbox_contract::TenantId>,
    ) -> ProviderCleanupResponse {
        let failed = |error: DaytonaDispatchError| ProviderCleanupResponse::Failed {
            identity: request.identity.clone(),
            message: error.to_string(),
        };
        let Some(ledger) = self.dispatch_ledger() else {
            return failed(DaytonaDispatchError::NotConfigured);
        };
        if request.identity.provider != ProviderKind::Daytona
            || &request.identity.target.worker_id != ledger.worker_id()
        {
            return failed(DaytonaDispatchError::TargetMismatch);
        }
        ledger
            .cleanup(request, tenant, |state| async move {
                if state.backend_cleaned {
                    return Ok(());
                }
                match state.receipt {
                    Some(receipt) => {
                        self.release_exact(&state.identity.lease_id, receipt.sandbox_id.as_str())
                            .await
                    }
                    None => self.release_labelled(&state.identity).await,
                }
            })
            .await
    }

    /// Deletes every sandbox labelled with the attempt, for an attempt whose receipt was never recorded: its
    /// allocation failed, maybe after Daytona made the sandbox, or the worker stopped during it. Confirmed only once
    /// the list comes back empty, so a sandbox that survives keeps the cleanup failing and the broker retrying.
    async fn release_labelled(&self, identity: &LeaseAttemptIdentity) -> Result<(), DaytonaDispatchError> {
        let labels = owner_labels(&identity.lease_id, Some(&identity.target.attempt_id));
        let found = self.api.list_labelled_sandboxes(&labels).await?;
        if found.is_empty() {
            return Ok(());
        }
        // The labels say each one is this attempt's, so it goes even while the lease holds another sandbox.
        for sandbox in &found {
            self.release_attempt_sandbox(&identity.lease_id, &sandbox.id, Held::MayDiffer)
                .await?;
        }
        if self.api.list_labelled_sandboxes(&labels).await?.is_empty() {
            Ok(())
        } else {
            Err(DaytonaDispatchError::SandboxesRemain)
        }
    }

    /// Deletes the receipt's `sandbox`, which must be the one the lease holds, if it holds one.
    async fn release_exact(&self, lease_id: &LeaseId, sandbox: &str) -> Result<(), DaytonaDispatchError> {
        self.release_attempt_sandbox(lease_id, sandbox, Held::MustMatch).await
    }

    /// Deletes the native snapshots `sandbox` still owns, then `sandbox` itself, and drops the lease if it holds
    /// `sandbox`. A sandbox that is already gone counts as deleted.
    async fn release_attempt_sandbox(
        &self,
        lease_id: &LeaseId,
        sandbox: &str,
        rule: Held,
    ) -> Result<(), DaytonaDispatchError> {
        let gate = self.lease_gate(lease_id);
        let _held = gate.lock().await;
        let held = self
            .active
            .lock()
            .await
            .get(lease_id.as_str())
            .map(|lease| lease.id.clone());
        let holds_it = held.as_deref() == Some(sandbox);
        if held.is_some() && !holds_it && rule == Held::MustMatch {
            return Err(DaytonaDispatchError::ForeignSandbox);
        }
        let api = self.clean_native_snapshots(sandbox).await?;
        let emitter = self.emitter(lease_id);
        run_phase(emitter.as_ref(), SandboxPhase::Reclaim, None, || async {
            api.delete_sandbox(sandbox).await.map(drop)
        })
        .await?;
        if holds_it {
            self.active.lock().await.remove(lease_id.as_str());
            self.exec.forget_lease(lease_id.as_str()).await;
        }
        Ok(())
    }
}

/// Whether a sandbox may be deleted while the lease holds a different one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Held {
    /// A receipt names the sandbox: any other held sandbox means the receipt and the lease disagree.
    MustMatch,
    /// The attempt's labels name the sandbox: a sandbox held for the lease belongs to someone else and stays.
    MayDiffer,
}
