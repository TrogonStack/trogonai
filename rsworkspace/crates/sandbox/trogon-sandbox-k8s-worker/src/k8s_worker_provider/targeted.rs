use std::sync::Arc;

use async_trait::async_trait;
use trogon_sandbox_contract::{
    LeaseAttemptIdentity, ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind,
    ProviderLease, TenantId,
};
use trogon_sandbox_protocol::{AttemptLedger, TargetedHost, refused_cleanup};

use crate::k8s_dispatch_store::K8sDispatchStore;
use crate::{K8sDispatchError, K8sTerminals, K8sWorkerError, K8sWorkerProvider};

pub(crate) struct K8sTargetedHost {
    pub(crate) provider: Arc<K8sWorkerProvider>,
    pub(crate) terminals: Arc<K8sTerminals>,
    pub(crate) store: Arc<K8sDispatchStore>,
}

#[async_trait]
impl TargetedHost for K8sTargetedHost {
    const PROVIDER: ProviderKind = ProviderKind::K8sMicroVm;
    type Error = K8sWorkerError;

    fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        Some(&self.store.ledger)
    }

    async fn dispatch(&self, payload: ProviderDispatchPayload) -> Result<ProviderLease, Self::Error> {
        let target = payload.target.ok_or(K8sDispatchError::Foreign)?;
        let identity = LeaseAttemptIdentity {
            provider: Self::PROVIDER,
            lease_id: payload.lease_id,
            target,
        };
        let lease = &identity.lease_id;
        let target = &identity.target;
        if self.has_unrecorded_allocation(lease).await? {
            return Err(K8sDispatchError::Foreign.into());
        }
        let receipt = self
            .store
            .ledger
            .dispatch(&identity, &payload.request.tenant, || async {
                let _gate = self.provider.authority_gate(lease).lock_owned().await;
                let mut receipt = self
                    .provider
                    .lease_locked(&payload.request, lease, Some(target))
                    .await?;
                receipt.epoch = target.epoch;
                Ok::<_, K8sWorkerError>(receipt)
            })
            .await?;
        let _gate = self.provider.authority_gate(lease).lock_owned().await;
        let Some((tenant, current)) = self.store.assignment(lease)? else {
            return Err(K8sDispatchError::Foreign.into());
        };
        if tenant != payload.request.tenant || current != *target {
            return Err(K8sDispatchError::Foreign.into());
        }
        // The broker may redeliver after restart or rollback. An old receipt alone cannot prove
        // the backing Job or Pod still exists. Check the pinned owner and its ready Pod.
        if !self.provider.active.lock().await.contains_key(lease) {
            // A Pod that was not ready when the worker restarted is served once it is.
            let unserved = self.provider.inner.confirmed_assignment_inventory(lease).await?;
            for mut item in unserved.into_iter().filter(|item| {
                item.lease_id == lease.as_str()
                    && !item.expired
                    && item.preparing_revision.is_none()
                    && item.allocation.is_some()
            }) {
                if self.store.observe(&mut item)? {
                    self.provider.adopt_observed(lease.clone(), item).await?;
                }
            }
        }
        let mut found = self.provider.inner.confirmed_assignment_inventory(lease).await?;
        let held = self
            .provider
            .active
            .lock()
            .await
            .get(lease)
            .cloned()
            .ok_or(K8sDispatchError::Foreign)?;
        for item in found.iter_mut().filter(|item| {
            item.lease_id == lease.as_str()
                && item.owner == held.owner
                && !item.expired
                && item.allocation.is_some()
                && item.pod.as_ref().is_some_and(|pod| held.resources.contains(pod))
        }) {
            if self.store.observe(item)? && item.pod.is_some() {
                return Ok(receipt);
            }
        }
        Err(K8sDispatchError::Foreign.into())
    }

    async fn cleanup(&self, request: &ProviderCleanupRequest, tenant: &TenantId) -> ProviderCleanupResponse {
        self.cleanup_assignment(request, Some(tenant)).await
    }
}

impl K8sTargetedHost {
    /// A fresh or mis-mounted PVC cannot settle a lease that still has targeted objects in the cluster.
    async fn has_unrecorded_allocation(
        &self,
        lease: &trogon_sandbox_contract::LeaseId,
    ) -> Result<bool, K8sWorkerError> {
        if self
            .store
            .ledger
            .has_lease(lease)
            .await
            .map_err(K8sDispatchError::from)?
        {
            return Ok(false);
        }
        let observed = self
            .provider
            .inner
            .confirmed_assignment_inventory(lease)
            .await?
            .iter()
            .any(|found| found.lease_id == lease.as_str() && found.allocation.is_some());
        // A concurrent first delivery may have acquired custody during the Kubernetes list.
        Ok(observed
            && !self
                .store
                .ledger
                .has_lease(lease)
                .await
                .map_err(K8sDispatchError::from)?)
    }

    /// An authority purge originates from the worker's own ledger. Broker requests carry the signed tenant.
    pub(crate) async fn cleanup_assignment(
        &self,
        request: &ProviderCleanupRequest,
        tenant: Option<&TenantId>,
    ) -> ProviderCleanupResponse {
        let lease = &request.identity.lease_id;
        // Reject a foreign tenant before the shared ledger can mark a live attempt cancelled.
        let custody = async {
            if self.has_unrecorded_allocation(lease).await? {
                return Err(K8sDispatchError::Foreign.into());
            }
            Ok::<_, K8sWorkerError>(self.store.assignment(lease)?)
        };
        let assignment = match custody.await {
            Ok(assignment) => assignment,
            Err(error) => {
                return ProviderCleanupResponse::Failed {
                    identity: request.identity.clone(),
                    message: error.to_string(),
                };
            }
        };
        if assignment.as_ref().is_some_and(|(owner, target)| {
            target == &request.identity.target && tenant.is_some_and(|signed| owner != signed)
        }) {
            return refused_cleanup(request);
        }
        self.store
            .ledger
            .cleanup(request, tenant, |state| async move {
                let _gate = self.provider.authority_gate(lease).lock_owned().await;
                // Cleanup can arrive while dispatch is still acquiring its first resource.
                // Re-read custody after the ledger has waited out that allocation.
                let Some((owner, target)) = self.store.assignment(lease)? else {
                    return Ok(());
                };
                if state.backend_cleaned || target != state.identity.target {
                    return Ok(());
                }
                if tenant.is_some_and(|signed| owner != *signed) {
                    return Err(K8sDispatchError::Foreign.into());
                }
                // Include writes accepted just before a lost response, even when no ready Pod exists.
                for found in self
                    .provider
                    .inner
                    .confirmed_assignment_inventory(lease)
                    .await?
                    .iter_mut()
                    .filter(|found| found.lease_id == lease.as_str() && found.allocation.is_some())
                {
                    self.store.observe(found)?;
                }
                let receipts = self.store.receipts(lease)?;
                // A cleanup that reclaims the lease's live sandbox ends its terminals first, as a cancel does, so a
                // client gets its Exit frame before the Job or Pod goes away. A lease still served by a newer
                // allocation keeps its sessions.
                let retiring = self
                    .provider
                    .active
                    .lock()
                    .await
                    .get(lease)
                    .is_none_or(|held| receipts.contains(&held.owner));
                if retiring {
                    self.terminals.close_lease(lease).await;
                }
                self.provider.inner.release_resources(&receipts).await?;
                let retired = {
                    let mut active = self.provider.active.lock().await;
                    if active.get(lease).is_some_and(|held| receipts.contains(&held.owner)) {
                        active.remove(lease);
                        true
                    } else {
                        !active.contains_key(lease)
                    }
                };
                {
                    let mut cleanup = self.provider.cleanup.lock().await;
                    if cleanup
                        .get(lease)
                        .is_some_and(|pending| pending.resources.iter().all(|r| receipts.contains(r)))
                    {
                        cleanup.remove(lease);
                    }
                }
                if retired {
                    self.provider.forget_lease_state(lease).await;
                }
                self.store.forget(lease)?;
                Ok::<_, K8sWorkerError>(())
            })
            .await
    }
}
