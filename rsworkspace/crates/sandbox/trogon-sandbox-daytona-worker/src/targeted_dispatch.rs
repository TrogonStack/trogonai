use std::sync::Arc;

use trogon_sandbox_contract::{
    LeaseAttemptIdentity, LeaseId, ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload,
    ProviderKind, ProviderLease, SandboxPhase, WorkerId,
};
use trogon_sandbox_protocol::{
    AttemptLedger, AuthorityConfig, AuthorityGuard, AuthorityOracle, run_phase, with_lifecycle,
};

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
        self.cleanup_dispatch_retiring(request, tenant, |_| async {}).await
    }

    /// [`cleanup_dispatch`](Self::cleanup_dispatch), running `retire` once the ledger has accepted the cleanup and
    /// the sandbox it names is the one the lease holds, or the lease holds none, just before that sandbox is
    /// deleted. A refused cleanup, or one naming a sandbox the lease no longer holds, never runs it, so a hook that
    /// ends the lease's terminals leaves a live sandbox's sessions alone.
    pub async fn cleanup_dispatch_retiring<R, Fut>(
        &self,
        request: &ProviderCleanupRequest,
        tenant: Option<&trogon_sandbox_contract::TenantId>,
        retire: R,
    ) -> ProviderCleanupResponse
    where
        R: FnOnce(LeaseId) -> Fut + Send,
        Fut: Future<Output = ()> + Send,
    {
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
                        self.release_exact(&state.identity.lease_id, receipt.sandbox_id.as_str(), retire)
                            .await
                    }
                    None => self.release_labelled(&state.identity, retire).await,
                }
            })
            .await
    }

    /// Deletes every sandbox labelled with the attempt, for an attempt whose receipt was never recorded: its
    /// allocation failed, maybe after Daytona made the sandbox, or the worker stopped during it. Confirmed only once
    /// the list comes back empty, so a sandbox that survives keeps the cleanup failing and the broker retrying.
    /// `retire` runs before the first deleted sandbox that is the one the lease holds, or when the lease holds none.
    async fn release_labelled<R, Fut>(
        &self,
        identity: &LeaseAttemptIdentity,
        retire: R,
    ) -> Result<(), DaytonaDispatchError>
    where
        R: FnOnce(LeaseId) -> Fut + Send,
        Fut: Future<Output = ()> + Send,
    {
        let labels = owner_labels(&identity.lease_id, Some(&identity.target.attempt_id));
        let found = self.api.list_labelled_sandboxes(&labels).await?;
        if found.is_empty() {
            return Ok(());
        }
        let mut retire = Some(retire);
        // The labels say each one is this attempt's, so it goes even while the lease holds another sandbox.
        for sandbox in &found {
            self.release_attempt_sandbox(&identity.lease_id, &sandbox.id, Held::MayDiffer, &mut retire)
                .await?;
        }
        if self.api.list_labelled_sandboxes(&labels).await?.is_empty() {
            Ok(())
        } else {
            Err(DaytonaDispatchError::SandboxesRemain)
        }
    }

    /// Deletes the receipt's `sandbox`, which must be the one the lease holds, if it holds one. `retire` runs first.
    async fn release_exact<R, Fut>(
        &self,
        lease_id: &LeaseId,
        sandbox: &str,
        retire: R,
    ) -> Result<(), DaytonaDispatchError>
    where
        R: FnOnce(LeaseId) -> Fut + Send,
        Fut: Future<Output = ()> + Send,
    {
        self.release_attempt_sandbox(lease_id, sandbox, Held::MustMatch, &mut Some(retire))
            .await
    }

    /// Deletes the native snapshots `sandbox` still owns, then `sandbox` itself, and drops the lease if it holds
    /// `sandbox`. A sandbox that is already gone counts as deleted. When the lease holds `sandbox` or none at all,
    /// `retire` is taken and run first; a sandbox beside the one the lease holds leaves it for the lease's own.
    async fn release_attempt_sandbox<R, Fut>(
        &self,
        lease_id: &LeaseId,
        sandbox: &str,
        rule: Held,
        retire: &mut Option<R>,
    ) -> Result<(), DaytonaDispatchError>
    where
        R: FnOnce(LeaseId) -> Fut + Send,
        Fut: Future<Output = ()> + Send,
    {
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
        if (held.is_none() || holds_it)
            && let Some(retire) = retire.take()
        {
            retire(lease_id.clone()).await;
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
