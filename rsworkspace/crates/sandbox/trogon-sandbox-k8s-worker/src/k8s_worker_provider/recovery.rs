use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use trogon_sandbox_contract::{LeaseId, NetworkPolicy, SandboxSpec};
use trogon_sandbox_providers::{ConfirmedK8sLease, K8sResourceKind, lease_request_secret_name};

use crate::active_k8s_lease::ActiveK8sLease;
use crate::{K8sWorkerError, K8sWorkerProvider, LeaseRecovery};

impl K8sWorkerProvider {
    /// Rebuilds the lease table from the cluster, so a restarted worker can
    /// still serve and cancel the leases it launched before. Lease Jobs whose
    /// lease can no longer run are torn down on the way. Must run before the
    /// worker takes lease requests: a lease launched concurrently would be
    /// recorded twice.
    pub async fn recover_leases(&self) -> Result<LeaseRecovery, K8sWorkerError> {
        let mut recovery = LeaseRecovery::default();
        let ready: HashSet<_> = match &self.dispatch_store {
            Some(store) => store
                .ledger
                .try_states()
                .await
                .map_err(crate::K8sDispatchError::from)?
                .into_iter()
                .filter(|state| state.phase == trogon_sandbox_protocol::AttemptPhase::Ready)
                .map(|state| state.identity.lease_id)
                .collect(),
            None => HashSet::new(),
        };
        for mut found in self.inner.confirmed_lease_inventory().await? {
            let lease_id = LeaseId::new(found.lease_id.clone());
            let _gate = self.authority_gate(&lease_id).lock_owned().await;
            if !self.observed_assignment(&mut found)? {
                continue;
            }
            if found.expired || found.preparing_revision.is_some() {
                if self.queue_observed_cleanup(&lease_id, &found).await {
                    match self.retry_lease_cleanup(&lease_id).await {
                        Ok(released) => recovery.swept += usize::from(released),
                        Err(error) => tracing::warn!(%lease_id, %error, "Kubernetes cleanup remains pending"),
                    }
                }
                continue;
            }
            if found.allocation.is_some() && !ready.contains(&lease_id) {
                continue;
            }
            let Some(pod) = found.pod else {
                continue;
            };
            let request = if let Some(secret) = found.resources.iter().find(|receipt| {
                receipt.kind() == K8sResourceKind::Secret
                    && receipt.name() == lease_request_secret_name(found.owner.name())
            }) {
                let request = self.load_request(found.owner.name()).await;
                // A Secret replaced between inventory and the read cannot supply a rollback request.
                if self.inner.resource_is_held(secret).await? {
                    request
                } else {
                    None
                }
            } else {
                None
            };
            let is_warm_pod = found.owner.kind() == K8sResourceKind::Pod;
            let request_persisted = request.is_some();
            let mut active = self.active.lock().await;
            if active.contains_key(&lease_id) {
                continue;
            }
            if is_warm_pod {
                recovery.warm += 1;
            } else {
                recovery.cold += 1;
            }
            active.insert(
                lease_id,
                ActiveK8sLease {
                    sandbox_id: found.owner.name().to_string(),
                    pod_name: pod.name().to_string(),
                    owner: found.owner,
                    resources: found.resources,
                    is_warm_pod,
                    request_persisted,
                    request,
                },
            );
        }
        Ok(recovery)
    }

    pub async fn sweep_expired_leases(&self) -> Result<usize, K8sWorkerError> {
        let inventory = self.inner.confirmed_lease_inventory().await;
        let mut error = None;
        let mut expired = HashSet::new();
        match inventory {
            Ok(found) => {
                for mut found in found
                    .into_iter()
                    .filter(|found| found.expired || found.preparing_revision.is_some())
                {
                    let lease = LeaseId::new(found.lease_id.clone());
                    // An allocation holds this gate until it has recorded its grant or failed.
                    let Ok(_gate) = self.authority_gate(&lease).try_lock_owned() else {
                        continue;
                    };
                    if self.observed_assignment(&mut found)? && self.queue_observed_cleanup(&lease, &found).await {
                        expired.insert(lease);
                    }
                }
            }
            Err(cause) => error = Some(cause.into()),
        }
        let pending: Vec<_> = self.cleanup.lock().await.keys().cloned().collect();
        let mut swept = 0;
        for lease in pending {
            let Ok(_gate) = self.authority_gate(&lease).try_lock_owned() else {
                continue;
            };
            match self.retry_lease_cleanup(&lease).await {
                Ok(released) => swept += usize::from(released && expired.contains(&lease)),
                Err(cause) => {
                    tracing::warn!(lease_id = %lease, error = %cause, "Kubernetes lease cleanup remains pending");
                    error.get_or_insert(cause);
                }
            }
        }
        error.map_or(Ok(swept), Err)
    }

    pub(super) fn observed_assignment(&self, found: &mut ConfirmedK8sLease) -> Result<bool, crate::K8sDispatchError> {
        match &self.dispatch_store {
            Some(store) => store.observe(found),
            None => Ok(found.allocation.is_none()),
        }
    }

    /// Called with the lease gate. Inventory may have observed a Job just before its
    /// allocation completed, so check local custody and the observed Job revision.
    async fn queue_observed_cleanup(&self, lease: &LeaseId, found: &ConfirmedK8sLease) -> bool {
        if self
            .active
            .lock()
            .await
            .get(lease)
            .is_some_and(|held| held.owner != found.owner || !found.expired)
        {
            return false;
        }
        self.cleanup
            .lock()
            .await
            .entry(lease.clone())
            .or_default()
            .observe(found)
    }

    async fn retry_lease_cleanup(&self, lease: &LeaseId) -> Result<bool, K8sWorkerError> {
        let Some(receipts) = self.confirmed_cleanup(lease).await? else {
            return Ok(false);
        };
        let different_owner = self
            .active
            .lock()
            .await
            .get(lease)
            .is_some_and(|held| !receipts.contains(&held.owner));
        if different_owner {
            self.inner.release_resources(&receipts).await?;
            self.cleanup.lock().await.remove(lease);
        } else {
            self.cancel_locked(lease).await?;
        }
        Ok(true)
    }

    /// Runs [`Self::sweep_expired_leases`] every `interval` until `cancel`.
    pub fn spawn_lease_sweeper(self: Arc<Self>, interval: Duration, cancel: tokio_util::sync::CancellationToken) {
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = ticker.tick() => match self.sweep_expired_leases().await {
                        Ok(0) => {}
                        Ok(swept) => tracing::info!(swept, "tore down expired leases"),
                        Err(error) => tracing::warn!(error = %error, "lease job sweep failed"),
                    },
                    _ = cancel.cancelled() => break,
                }
            }
        });
    }

    /// Makes the request kept for a rollback carry `policy`, so a rebuilt
    /// sandbox never starts under a policy the lease no longer has. When the
    /// request is also stored in the cluster, the stored copy follows.
    pub(super) async fn record_policy_in_request(&self, lease_id: &LeaseId, policy: &NetworkPolicy) {
        let updated = {
            let mut active = self.active.lock().await;
            active.get_mut(lease_id).and_then(|lease| {
                let request = lease.request.as_mut()?;
                let current = Arc::make_mut(request);
                let mut parts = current.spec.clone().into_parts();
                parts.network_policy = Some(policy.clone());
                match SandboxSpec::new(parts) {
                    Ok(spec) => current.spec = spec,
                    Err(error) => {
                        tracing::warn!(%lease_id, %error, "could not record the network policy in the lease request");
                        return None;
                    }
                }
                Some((
                    lease.owner.clone(),
                    lease.is_warm_pod,
                    lease.request_persisted,
                    Arc::clone(request),
                ))
            })
        };
        if let Some((owner, _warm, true, request)) = updated
            && let Some(receipt) = self.persist_request(&self.inner, &owner, lease_id, &request).await
            && let Some(active) = self.active.lock().await.get_mut(lease_id)
        {
            if let Some(store) = &self.dispatch_store
                && let Err(error) = store.record_dependent(&owner, &receipt)
            {
                tracing::warn!(%lease_id,%error,"could not record updated rollback Secret");
            }
            active.resources.retain(|held| held != &receipt);
            active.resources.push(receipt);
        }
    }
}
