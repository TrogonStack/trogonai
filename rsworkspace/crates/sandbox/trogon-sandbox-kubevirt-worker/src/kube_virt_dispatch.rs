use std::path::Path;
use std::sync::Arc;

use trogon_sandbox_contract::{
    LeaseAttemptIdentity, ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind,
    ProviderLease, TenantId,
};
use trogon_sandbox_protocol::{
    AttemptLedger, AttemptLedgerError, LifecycleEmitter, ProviderError, reject_unsupported_guest,
    reject_unsupported_privileged,
};

use crate::launch_lease::launch_lease;
use crate::{KubeVirtProvider, KubeVirtProviderError};

/// One worker's durable dispatch ledger and the custody journal for its VMs and disks.
pub struct KubeVirtDispatch<'a> {
    pub(crate) provider: &'a KubeVirtProvider,
    pub(crate) ledger: &'a AttemptLedger,
}

impl KubeVirtProvider {
    /// Opens the worker's attempt ledger alongside its durable custody directory.
    pub fn with_dispatch_ledger(mut self, path: &Path) -> Result<Self, KubeVirtProviderError> {
        self.journal.check_ledger_path(path)?;
        self.ledger = Some(Arc::new(AttemptLedger::open_for_adoption(
            path,
            ProviderKind::KubeVirt,
            Some(self.worker_id().clone()),
        )?));
        Ok(self)
    }
}

impl KubeVirtDispatch<'_> {
    /// Replays a receipt only while the same assignment still holds the VM.
    pub async fn lease(
        &self,
        dispatch: &ProviderDispatchPayload,
        emitter: &dyn LifecycleEmitter,
    ) -> Result<ProviderLease, ProviderError> {
        let target = dispatch
            .target
            .clone()
            .ok_or_else(|| ProviderError::backend(AttemptLedgerError::ForeignIdentity))?;
        let identity = LeaseAttemptIdentity {
            lease_id: dispatch.lease_id.clone(),
            provider: ProviderKind::KubeVirt,
            target,
        };
        let receipt = self
            .ledger
            .dispatch(&identity, &dispatch.request.tenant, || async {
                reject_unsupported_privileged(&dispatch.request.spec, self.provider.profile())?;
                reject_unsupported_guest(&dispatch.request.spec, self.provider.profile().placement.guest)?;
                trogon_sandbox_protocol::reject_unsupported_vault_binding(
                    &dispatch.request.spec,
                    self.provider.profile(),
                )?;
                let allocate = async {
                    let mut lease = self
                        .provider
                        .lease_inner(&dispatch.request, &dispatch.lease_id, Some(&identity.target))
                        .await
                        .map_err(ProviderError::backend)?;
                    lease.epoch = identity.target.epoch;
                    Ok(lease)
                };
                launch_lease(allocate, emitter, dispatch).await
            })
            .await?;
        let _gate = self.provider.authority_gate(&dispatch.lease_id).lock_owned().await;
        let current = self
            .provider
            .journal
            .get(&dispatch.lease_id)
            .map_err(ProviderError::backend)?;
        if !current.is_some_and(|record| {
            record.target.as_ref() == Some(&identity.target)
                && record.tenant == dispatch.request.tenant
                && record.phase == crate::CustodyPhase::Ready
                && record
                    .resources
                    .vm
                    .as_ref()
                    .is_some_and(|vm| vm.name == receipt.sandbox_id.as_str())
        }) {
            return Err(ProviderError::backend(KubeVirtProviderError::ForeignResource));
        }
        Ok(receipt)
    }

    /// Closes terminals and deletes resources only while the custody record still names the signed assignment.
    pub async fn cleanup(
        &self,
        request: &ProviderCleanupRequest,
        tenant: &TenantId,
        close_terminals: impl Future<Output = ()>,
    ) -> ProviderCleanupResponse {
        self.ledger
            .cleanup(request, Some(tenant), |state| async move {
                if state.backend_cleaned {
                    return Ok(());
                }
                let lease = &state.identity.lease_id;
                let _gate = self.provider.authority_gate(lease).lock_owned().await;
                let Some(record) = self.provider.journal.get(lease)? else {
                    if self.provider.holds_any(lease).await {
                        return Err(KubeVirtProviderError::CustodyMissing);
                    }
                    return Ok(());
                };
                // A new allocation cannot acquire custody until its predecessor has finished cleanup.
                if record.target.as_ref() != Some(&state.identity.target) {
                    return Ok(());
                }
                if &record.tenant != tenant {
                    return Err(KubeVirtProviderError::ForeignResource);
                }
                close_terminals.await;
                self.provider.cancel_locked(lease).await
            })
            .await
    }
}
