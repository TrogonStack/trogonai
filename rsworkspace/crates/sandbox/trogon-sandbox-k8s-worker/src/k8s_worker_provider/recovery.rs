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
        let ready = self.ready_assignments().await?;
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
            match self.adopt_observed(lease_id, found).await? {
                Some(true) => recovery.warm += 1,
                Some(false) => recovery.cold += 1,
                None => {}
            }
        }
        Ok(recovery)
    }

    /// The leases whose targeted attempt reached `Ready`: only those may be adopted from the cluster.
    async fn ready_assignments(&self) -> Result<HashSet<LeaseId>, K8sWorkerError> {
        let Some(store) = &self.dispatch_store else {
            return Ok(HashSet::new());
        };
        Ok(store
            .ledger
            .try_states()
            .await
            .map_err(crate::K8sDispatchError::from)?
            .into_iter()
            .filter(|state| state.phase == trogon_sandbox_protocol::AttemptPhase::Ready)
            .map(|state| state.identity.lease_id)
            .collect())
    }

    /// Serves a lease observed in the cluster that this worker does not serve yet, once its sandbox Pod is ready.
    /// Called with the lease gate, for a lease whose assignment was observed and is neither expired nor preparing.
    /// Returns whether a warm Pod or a Job was adopted, or `None` when the Pod is not ready, the lease is already
    /// served, or its cleanup is pending.
    pub(super) async fn adopt_observed(
        &self,
        lease_id: LeaseId,
        found: ConfirmedK8sLease,
    ) -> Result<Option<bool>, K8sWorkerError> {
        let Some(pod) = found.pod else {
            return Ok(None);
        };
        if self.cleanup.lock().await.contains_key(&lease_id) {
            return Ok(None);
        }
        let request = if let Some(secret) = found.resources.iter().find(|receipt| {
            receipt.kind() == K8sResourceKind::Secret && receipt.name() == lease_request_secret_name(found.owner.name())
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
        let mut active = self.active.lock().await;
        if active.contains_key(&lease_id) {
            return Ok(None);
        }
        active.insert(
            lease_id,
            ActiveK8sLease {
                sandbox_id: found.owner.name().to_string(),
                pod_name: pod.name().to_string(),
                owner: found.owner,
                resources: found.resources,
                is_warm_pod,
                request_persisted: request.is_some(),
                request,
            },
        );
        Ok(Some(is_warm_pod))
    }

    /// Tears down expired and interrupted leases, retries pending cleanup, and adopts a lease whose Pod was not
    /// ready when the worker started, such as one rescheduled by the same node move that restarted the worker.
    /// Returns how many expired or interrupted leases it released.
    pub async fn sweep_expired_leases(&self) -> Result<usize, K8sWorkerError> {
        let mut error = None;
        let mut reclaimed = HashSet::new();
        match self.inner.confirmed_lease_inventory().await {
            Ok(found) => {
                let ready = match self.ready_assignments().await {
                    Ok(ready) => ready,
                    Err(cause) => {
                        error = Some(cause);
                        HashSet::new()
                    }
                };
                for mut found in found {
                    let lease = LeaseId::new(found.lease_id.clone());
                    // An allocation holds this gate until it has recorded its grant or failed.
                    let Ok(_gate) = self.authority_gate(&lease).try_lock_owned() else {
                        continue;
                    };
                    match self.observed_assignment(&mut found) {
                        Ok(true) => {}
                        Ok(false) => continue,
                        Err(cause) => {
                            error.get_or_insert(cause.into());
                            continue;
                        }
                    }
                    if found.expired || found.preparing_revision.is_some() {
                        if self.queue_observed_cleanup(&lease, &found).await {
                            reclaimed.insert(lease);
                        }
                    } else if (found.allocation.is_none() || ready.contains(&lease))
                        && let Err(cause) = self.adopt_observed(lease, found).await
                    {
                        error.get_or_insert(cause);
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
                Ok(released) => swept += usize::from(released && reclaimed.contains(&lease)),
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
                        Ok(swept) => tracing::info!(swept, "tore down expired or interrupted leases"),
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
