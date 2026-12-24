use std::collections::BTreeMap;

use trogon_sandbox_contract::{
    CancelIntent, LeaseAttemptIdentity, LeaseId, LeaseRequest, ProviderCleanupRequest, ProviderCleanupResponse,
    ProviderDispatchPayload, ProviderKind, ProviderLease, TenantId,
};

use crate::Agent37Provider;
use crate::Agent37ProviderError;
use crate::agent37_provider::LeaseRecord;
use crate::check::ensure;
use crate::constants::{META_ATTEMPT, META_LEASE};
use crate::{Instance, InstanceId, InstanceShape};

impl Agent37Provider {
    /// Deletes every instance this worker owns. Returns how many were deleted.
    pub async fn recover(&self) -> Result<usize, Agent37ProviderError> {
        let _guard = self.allocation.lock().await;
        let mut count = 0;
        for instance in self.api.list().await? {
            if self.owned(&instance) {
                for state in self.ledger.try_states().await? {
                    if instance.metadata(META_ATTEMPT) == Some(state.identity.target.attempt_id.as_str())
                        && instance.metadata(META_LEASE) == Some(state.identity.lease_id.as_str())
                        && state.phase != trogon_sandbox_protocol::AttemptPhase::Cleaned
                    {
                        self.record_instance(&instance.id, Some(&state.identity)).await?;
                    }
                }
                self.destroy_owned(&instance.id).await?;
                count += 1;
            }
        }
        self.active.lock().await.clear();
        Ok(count)
    }

    pub async fn shutdown(&self) -> Result<(), Agent37ProviderError> {
        self.recover().await.map(|_| ())
    }

    pub(crate) async fn lease_inner(
        &self,
        request: &LeaseRequest,
        lease: &LeaseId,
        identity: Option<&LeaseAttemptIdentity>,
    ) -> Result<ProviderLease, Agent37ProviderError> {
        let network = self.validate_lease(request)?;
        let spec = &request.spec;
        // Funding is checked here, past the ledger's replay of a finished attempt, so a replay is still answered
        // while the wallet is empty.
        if let Err(error) = self.ensure_funded() {
            return Err(self.refuse(identity, error).await);
        }
        let _guard = self.allocation.lock().await;
        let free = !self.holds_lease(lease).await && self.current_leases().await < self.config.max_leases;
        if !free {
            return Err(self.refuse(identity, Agent37ProviderError::Capacity).await);
        }
        let shape = match InstanceShape::fit(spec.vcpu_millis(), spec.memory_mib()) {
            Ok(shape) => shape,
            Err(error) => return Err(self.refuse(identity, error).await),
        };
        let instance = self.create(shape, network, spec.exposed_ports(), identity).await?;
        let prepared = self.prepare(&instance, spec.working_dir()).await;
        let cwd = match prepared {
            Ok(cwd) => cwd,
            Err(error) => {
                self.destroy_owned(&instance.id).await?;
                return Err(error);
            }
        };
        let receipt = Self::receipt(&instance.id, lease)?;
        let public_urls = instance
            .public_ports()
            .iter()
            .map(|port| (port.port, port.url.clone()))
            .collect::<BTreeMap<_, _>>();
        self.active.lock().await.insert(
            lease.clone(),
            LeaseRecord {
                instance: instance.id,
                cwd,
                env: spec.env().clone(),
                public_urls,
            },
        );
        Ok(receipt)
    }

    async fn prepare(&self, instance: &Instance, working_dir: Option<&str>) -> Result<String, Agent37ProviderError> {
        self.wait_running(&instance.id).await?;
        let cwd = match (working_dir, instance.mount_path.as_deref()) {
            (Some(cwd), _) => cwd.to_owned(),
            (None, Some(mount)) => format!("{}/workspace", mount.trim_end_matches('/')),
            (None, None) => {
                return Err(Agent37ProviderError::Backend(
                    "Agent37 did not report the instance mount path",
                ));
            }
        };
        self.prepare_workspace(&instance.id, &cwd).await?;
        Ok(cwd)
    }

    async fn prepare_workspace(&self, instance: &InstanceId, cwd: &str) -> Result<(), Agent37ProviderError> {
        let output = self
            .guest_shell(instance, crate::constants::MAKE_WORKSPACE, &[cwd])
            .await?;
        ensure(
            output.exit_code == 0,
            Agent37ProviderError::Backend("workspace setup failed"),
        )
    }

    /// Runs a dispatch that carries the assignment the broker made, through the durable ledger.
    pub async fn lease_dispatch(
        &self,
        dispatch: &ProviderDispatchPayload,
    ) -> Result<ProviderLease, Agent37ProviderError> {
        let request = &dispatch.request;
        ensure(
            dispatch.resolved_drives.is_empty() && request.spec.drives().is_empty(),
            Agent37ProviderError::Rejected("drives are unavailable on Agent37"),
        )?;
        self.validate_lease(request)?;
        let Some(target) = dispatch.target.clone() else {
            return self.lease_inner(request, &dispatch.lease_id, None).await;
        };
        let identity = LeaseAttemptIdentity {
            lease_id: dispatch.lease_id.clone(),
            provider: ProviderKind::Agent37,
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
    /// done instead of searching Agent37 for an instance that was never made. It runs after the dispatch has
    /// released the attempt's gate, which a cleanup needs.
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
            other => tracing::warn!(?other, "could not durably close a refused Agent37 attempt"),
        }
    }
}
