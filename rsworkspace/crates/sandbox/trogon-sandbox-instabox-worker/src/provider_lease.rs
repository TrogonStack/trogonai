use std::collections::BTreeMap;

use trogon_sandbox_contract::{
    CancelIntent, LeaseAttemptIdentity, LeaseError, LeaseId, LeaseRequest, ProviderCleanupRequest,
    ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind, ProviderLease, TenantId,
};
use trogon_sandbox_protocol::AttemptPhase;

use crate::check::ensure;
use crate::constants::{META_ATTEMPT, META_LEASE};
use crate::machine_size::MachineSize;
use crate::{InstaboxProvider, InstaboxProviderError, MachineId};

/// What the worker remembers about one held lease.
#[derive(Clone)]
pub(crate) struct LeaseRecord {
    pub(crate) machine: MachineId,
    pub(crate) cwd: String,
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) public_urls: BTreeMap<u16, String>,
}

pub(crate) fn mutation_key(action: &str) -> String {
    format!("instabox-{action}-{}", uuid::Uuid::new_v4().simple())
}

/// How a failed lease operation is reported to the caller.
pub(crate) fn denial(lease: &LeaseId, error: &InstaboxProviderError) -> LeaseError {
    match error {
        InstaboxProviderError::NotHeld => LeaseError::LeaseNotFound {
            lease_id: lease.clone(),
        },
        InstaboxProviderError::Rejected(reason) => LeaseError::InvalidSpec {
            reason: (*reason).to_owned(),
        },
        other => LeaseError::Backend {
            message: other.to_string(),
        },
    }
}

impl InstaboxProvider {
    /// Deletes every machine this worker owns. Returns how many were deleted.
    pub async fn recover(&self) -> Result<usize, InstaboxProviderError> {
        let _guard = self.allocation.lock().await;
        let mut count = 0;
        for machine in self.api.list().await? {
            if self.owns(&machine) {
                for state in self.ledger.try_states().await? {
                    if machine.metadata(META_ATTEMPT) == Some(state.identity.target.attempt_id.as_str())
                        && machine.metadata(META_LEASE) == Some(state.identity.lease_id.as_str())
                        && state.phase != AttemptPhase::Cleaned
                    {
                        self.record_machine(&machine.id, Some(&state.identity)).await?;
                    }
                }
                self.destroy_owned(&machine.id).await?;
                count += 1;
            }
        }
        self.active.lock().await.clear();
        Ok(count)
    }

    pub async fn shutdown(&self) -> Result<(), InstaboxProviderError> {
        self.recover().await.map(|_| ())
    }

    pub(crate) async fn lease_inner(
        &self,
        request: &LeaseRequest,
        lease: &LeaseId,
        identity: Option<&LeaseAttemptIdentity>,
    ) -> Result<ProviderLease, InstaboxProviderError> {
        self.validate_lease(request)?;
        let _guard = self.allocation.lock().await;
        let free = !self.holds_lease(lease).await && self.current_leases().await < self.config.max_leases();
        if !free {
            return Err(self.refuse(identity, InstaboxProviderError::Capacity).await);
        }
        let size = MachineSize::fit(request.spec.vcpu_millis(), request.spec.memory_mib())?;
        let machine = self.create_machine(size, identity).await?;
        let public_urls = match self.publish_ports(&machine.id, request.spec.exposed_ports()).await {
            Ok(public_urls) => public_urls,
            Err(error) => {
                let _ = self.destroy_owned(&machine.id).await;
                return Err(error);
            }
        };
        self.active.lock().await.insert(
            lease.clone(),
            LeaseRecord {
                machine: machine.id.clone(),
                cwd: request.spec.working_dir().unwrap_or("/data/home").to_owned(),
                env: request.spec.env().clone(),
                public_urls,
            },
        );
        Self::receipt(&machine.id, lease)
    }

    /// Runs a dispatch that carries the assignment the broker made, through the durable ledger.
    pub async fn lease_dispatch(
        &self,
        dispatch: &ProviderDispatchPayload,
    ) -> Result<ProviderLease, InstaboxProviderError> {
        let request = &dispatch.request;
        ensure(
            dispatch.resolved_drives.is_empty() && request.spec.drives().is_empty(),
            InstaboxProviderError::Rejected("drives are unavailable on InstaBox"),
        )?;
        self.validate_lease(request)?;
        let Some(target) = dispatch.target.clone() else {
            return self.lease_inner(request, &dispatch.lease_id, None).await;
        };
        let identity = LeaseAttemptIdentity {
            lease_id: dispatch.lease_id.clone(),
            provider: ProviderKind::Instabox,
            target,
        };
        let result = self
            .ledger
            .dispatch(&identity, &request.tenant, || {
                self.lease_inner(request, &dispatch.lease_id, Some(&identity))
            })
            .await;
        if result.is_err() {
            self.close_refused(&identity, &request.tenant).await;
        }
        result
    }

    /// Durably closes an attempt that stopped before anything was allocated, so a cleanup after a restart finds it
    /// done instead of searching InstaBox for a machine that was never made.
    async fn close_refused(&self, identity: &LeaseAttemptIdentity, tenant: &TenantId) {
        let attempt = identity.target.attempt_id.as_str();
        if !self.refused.lock().await.contains(attempt) {
            return;
        }
        let request = ProviderCleanupRequest {
            identity: identity.clone(),
            intent: CancelIntent::Purge,
        };
        match self
            .ledger
            .cleanup(&request, Some(tenant), |_| async {
                Ok::<_, std::convert::Infallible>(())
            })
            .await
        {
            ProviderCleanupResponse::Cleaned { .. } => {
                self.refused.lock().await.remove(attempt);
            }
            other => tracing::warn!(?other, "could not durably close a refused InstaBox attempt"),
        }
    }

    /// Tears down the attempt a cleanup request names, wherever its machine is, for the worker's own authority
    /// path, whose cleanups carry no signed scope and so name no tenant for the ledger to check.
    pub async fn cleanup_dispatch(&self, request: &ProviderCleanupRequest) -> ProviderCleanupResponse {
        self.cleanup_for(request, None).await
    }

    /// Tears down the attempt a cleanup request names for a tenant whose signed scope names that assignment.
    pub async fn cleanup_dispatch_as(
        &self,
        request: &ProviderCleanupRequest,
        tenant: &TenantId,
    ) -> ProviderCleanupResponse {
        self.cleanup_for(request, Some(tenant)).await
    }

    async fn cleanup_for(
        &self,
        request: &ProviderCleanupRequest,
        tenant: Option<&TenantId>,
    ) -> ProviderCleanupResponse {
        self.ledger
            .cleanup(request, tenant, |state| async move {
                if state.backend_cleaned {
                    return Ok(());
                }
                let _guard = self.allocation.lock().await;
                let id = match state.receipt {
                    Some(receipt) => MachineId::new(receipt.sandbox_id.as_str())?,
                    None if self
                        .refused
                        .lock()
                        .await
                        .contains(state.identity.target.attempt_id.as_str()) =>
                    {
                        return Ok(());
                    }
                    None => self.find_attempt_machine(&state.identity).await?,
                };
                if let Some(active) = self.active.lock().await.get(&state.identity.lease_id) {
                    ensure(active.machine == id, InstaboxProviderError::DifferentAttempt)?;
                }
                self.destroy_owned(&id).await?;
                self.active.lock().await.remove(&state.identity.lease_id);
                Ok::<_, InstaboxProviderError>(())
            })
            .await
    }

    pub(crate) async fn forget(&self, lease: &LeaseId) {
        self.active.lock().await.remove(lease);
    }

    pub(crate) async fn refuse(
        &self,
        identity: Option<&LeaseAttemptIdentity>,
        error: impl Into<InstaboxProviderError>,
    ) -> InstaboxProviderError {
        if let Some(identity) = identity {
            self.refused
                .lock()
                .await
                .insert(identity.target.attempt_id.as_str().to_owned());
        }
        error.into()
    }
}
