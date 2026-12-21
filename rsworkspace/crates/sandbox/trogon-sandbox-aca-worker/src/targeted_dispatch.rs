use std::sync::Arc;

use trogon_sandbox_contract::{
    LeaseAttemptIdentity, LeaseId, ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload,
    ProviderKind, ProviderLease, SandboxId, TenantId, WorkerId,
};
use trogon_sandbox_protocol::subjects::evidence_subject;
use trogon_sandbox_protocol::{
    AttemptLedger, AuthorityConfig, AuthorityGuard, AuthorityOracle, reject_unsupported_guest,
    reject_unsupported_privileged,
    AttemptLedger, AuthorityConfig, AuthorityGuard, AuthorityOracle, reject_unsupported_privileged,
    reject_unsupported_vault_binding,
};

use crate::constants::CLEANUP_CREDENTIAL_TTL_SECONDS;
use crate::{AcaDispatchError, AcaWorkerProvider, PROFILE, SessionIdentifier};

impl AcaWorkerProvider {
    /// Keeps targeted dispatches in `ledger`, so a repeat of an attempt gets its first receipt and a cleanup is
    /// confirmed only once the session is gone. Binds the provider to the ledger's worker id.
    pub fn configure_dispatch_ledger(&self, ledger: Arc<AttemptLedger>) -> Result<(), AcaDispatchError> {
        self.bind_worker(ledger.worker_id())?;
        self.ledger.set(ledger).map_err(|_| AcaDispatchError::AlreadyConfigured)
    }

    /// The authority guard for this provider as `worker_id`. With a dispatch ledger it also reports the attempts the
    /// ledger queued for cleanup, so the broker ends the leases a restart lost.
    pub fn authority_guard(
        self: &Arc<Self>,
        config: AuthorityConfig,
        worker_id: WorkerId,
        oracle: Arc<dyn AuthorityOracle>,
    ) -> AuthorityGuard {
        AuthorityGuard::new(config, worker_id, oracle, self.clone())
    }

    /// The ledger targeted dispatches are kept in, when the worker keeps one.
    pub fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        self.ledger.get()
    }

    /// Leases the session a targeted dispatch names, once per attempt. A repeat gets the first receipt, and an
    /// attempt that was cleaned up is refused.
    ///
    /// The session identifier is chosen here and recorded before the session exists, so a cleanup can always name
    /// the session to delete: after a failed allocation, and after a crash in the middle of one.
    pub async fn lease_dispatch(&self, dispatch: &ProviderDispatchPayload) -> Result<ProviderLease, AcaDispatchError> {
        let ledger = self.dispatch_ledger().ok_or(AcaDispatchError::NotConfigured)?;
        let target = dispatch.target.clone().ok_or(AcaDispatchError::Untargeted)?;
        if &target.worker_id != ledger.worker_id() {
            return Err(AcaDispatchError::TargetMismatch);
        }
        reject_unsupported_privileged(&dispatch.request.spec, &PROFILE)?;
        reject_unsupported_guest(&dispatch.request.spec, PROFILE.placement.guest)?;
        reject_unsupported_vault_binding(&dispatch.request.spec, &PROFILE)?;
        let identity = LeaseAttemptIdentity {
            lease_id: dispatch.lease_id.clone(),
            provider: ProviderKind::AzureContainerApps,
            target,
        };
        ledger
            .dispatch(&identity, &dispatch.request.tenant, || async {
                let session = SessionIdentifier::generate();
                let planned = ProviderLease {
                    epoch: identity.target.epoch,
                    sandbox_id: SandboxId::new(session.as_str())?,
                    evidence_subject: evidence_subject(&dispatch.lease_id),
                    worker_id: None,
                    attempt_id: None,
                };
                ledger.record_backend_receipt(&identity, planned).await?;
                let mut lease = self.lease_inner(&dispatch.request, &dispatch.lease_id, session).await?;
                lease.epoch = identity.target.epoch;
                Ok::<_, AcaDispatchError>(lease)
            })
            .await
    }

    /// Deletes the session a targeted cleanup names, with a credential for `tenant`, and records the result. The
    /// session is found by the attempt's receipt, so a cleanup still works after a restart lost the worker's own
    /// record of the lease.
    pub async fn cleanup_dispatch(
        &self,
        request: &ProviderCleanupRequest,
        tenant: &TenantId,
    ) -> ProviderCleanupResponse {
        let failed = |error: AcaDispatchError| ProviderCleanupResponse::Failed {
            identity: request.identity.clone(),
            message: error.to_string(),
        };
        let Some(ledger) = self.dispatch_ledger() else {
            return failed(AcaDispatchError::NotConfigured);
        };
        if request.identity.provider != ProviderKind::AzureContainerApps
            || &request.identity.target.worker_id != ledger.worker_id()
        {
            return failed(AcaDispatchError::TargetMismatch);
        }
        ledger
            .cleanup(request, Some(tenant), |state| async move {
                if state.backend_cleaned {
                    return Ok(());
                }
                // The session is recorded before any call names it, so an attempt without one never reached the
                // data plane and has nothing to delete.
                let Some(receipt) = state.receipt else {
                    return Ok(());
                };
                let session = SessionIdentifier::new(receipt.sandbox_id.as_str());
                self.release_exact(&state.identity.lease_id, &session, tenant).await
            })
            .await
    }

    /// Ends `session` for `lease_id`. A session this worker still holds goes through the usual cleanup, which syncs
    /// its volume first; one it lost track of is deleted outright. A session that is already gone counts as deleted.
    async fn release_exact(
        &self,
        lease_id: &LeaseId,
        session: &SessionIdentifier,
        tenant: &TenantId,
    ) -> Result<(), AcaDispatchError> {
        let gate = self.lease_gate(lease_id);
        let _held = gate.lock().await;
        let held = self
            .active
            .lock()
            .await
            .get(lease_id)
            .map(|lease| (lease.session.clone(), lease.tenant.clone()));
        match held {
            Some((held_session, _)) if held_session != *session => Err(AcaDispatchError::ForeignSession),
            Some((_, held_tenant)) if held_tenant != *tenant => Err(AcaDispatchError::ForeignTenant),
            Some(_) => {
                self.cleanup_locked(lease_id).await?;
                Ok(())
            }
            None => {
                let bearer = self.bearer(tenant, CLEANUP_CREDENTIAL_TTL_SECONDS).await?;
                self.api.delete_session(&bearer, session).await?;
                Ok(())
            }
        }
    }
}
