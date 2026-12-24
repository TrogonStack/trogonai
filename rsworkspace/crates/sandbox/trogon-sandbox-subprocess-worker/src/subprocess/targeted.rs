use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use trogon_sandbox_contract::{
    CapabilitySupport, LeaseAttemptIdentity, ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload,
    ProviderKind, ProviderLease, SandboxId, TenantId, WorkerDispatchProtocol,
};
use trogon_sandbox_protocol::{
    AttemptLedger, AttemptLedgerError, CleanupState, LedgerFailure, TargetedHost, global_verifier, subjects,
};

use super::{SubprocessWorker, lease_limits};
use crate::constants::CANCEL_CONFIRMATION_TIMEOUT;
use crate::isolation::limits::{CgroupReceipt, LimitGuard, ResourceEnforcer, ResourceLimits};
use crate::lease_launch::MaterializedWorkspace;

mod workspace_slots;
use workspace_slots::{HeldWorkspace, WorkspaceSlots};
pub use workspace_slots::{WorkspaceSlotsConfig, run_checkout_helper};

pub(super) struct PreparedAssignment {
    pub(super) sandbox_id: SandboxId,
    pub(super) owned: LimitGuard,
    workspace: Option<HeldWorkspace>,
}

impl PreparedAssignment {
    pub(super) fn materialize_workspace(&self) -> Option<MaterializedWorkspace> {
        self.workspace.as_ref().map(HeldWorkspace::materialize)
    }

    pub(super) fn objects_bind(&self) -> Option<crate::launch::ExtraBind> {
        self.workspace.as_ref().and_then(HeldWorkspace::objects_bind)
    }

    pub(super) async fn stop(self) {
        self.owned.release().await;
        drop(self.workspace);
    }
}

#[derive(Clone)]
pub struct TargetedSubprocess {
    worker: Arc<SubprocessWorker>,
    ledger: Arc<AttemptLedger>,
    limits: ResourceEnforcer,
    slots: Option<Arc<WorkspaceSlots>>,
}

#[derive(Debug, thiserror::Error)]
#[error(transparent)]
pub struct SubprocessDispatchError(#[from] anyhow::Error);

impl LedgerFailure for SubprocessDispatchError {
    fn ledger_failure(&self) -> Option<&AttemptLedgerError> {
        self.0.downcast_ref()
    }
}

impl TargetedSubprocess {
    pub fn new(
        worker: Arc<SubprocessWorker>,
        ledger: Arc<AttemptLedger>,
        ledger_path: &Path,
        slot_config: Option<WorkspaceSlotsConfig<'_>>,
    ) -> Result<Self> {
        global_verifier().fresh_command_launch_fence()?;
        let limits = worker
            .targeted_limits
            .clone()
            .context("targeted subprocess intake requires an explicit delegated cgroup")?;
        let claims = std::path::absolute(ledger_path)?.with_extension("slot-claims");
        let slots = WorkspaceSlots::open(claims, slot_config, &worker.config.workspace_root)?;
        let host = Self {
            worker,
            ledger,
            limits,
            slots: slots.map(Arc::new),
        };
        host.root()?;
        Ok(host)
    }

    fn root(&self) -> Result<&Path> {
        self.limits
            .lease_root()
            .context("targeted subprocess intake requires a delegated cgroup v2 root")
    }

    async fn launch_assigned(&self, payload: ProviderDispatchPayload) -> Result<ProviderLease> {
        global_verifier().fresh_command_launch_fence()?;
        let target = payload
            .target
            .context("targeted subprocess dispatch omitted its assignment")?;
        ensure!(
            &target.worker_id == self.ledger.worker_id() && target.epoch.is_some(),
            "targeted subprocess dispatch must name this worker and its lease epoch"
        );
        let identity = LeaseAttemptIdentity {
            provider: ProviderKind::Subprocess,
            lease_id: payload.lease_id,
            target,
        };
        let request = payload.request;
        if let Some(slots) = &self.slots {
            slots.check_mount(request.spec.workspace())?;
        }
        self.ledger
            .dispatch(&identity, &request.tenant, || async {
                let checkout = match &self.slots {
                    Some(slots) => slots
                        .match_checkout(&identity, &request)?
                        .map(|checkout| (slots, checkout)),
                    None => None,
                };
                let payload_limits = lease_limits(&request);
                let preparation_limits = ResourceLimits::default();
                let first_limits = if checkout.is_some() {
                    &preparation_limits
                } else {
                    &payload_limits
                };
                let owned = self.limits.prepare(first_limits)?.into_guard();
                let sandbox_id = CgroupReceipt::capture(&owned, self.root()?)?.encode()?;
                let receipt = ProviderLease {
                    sandbox_id: sandbox_id.clone(),
                    evidence_subject: subjects::evidence_subject(&identity.lease_id),
                    worker_id: Some(identity.target.worker_id.clone()),
                    attempt_id: Some(identity.target.attempt_id.clone()),
                    epoch: identity.target.epoch,
                };
                self.ledger.record_backend_receipt(&identity, receipt.clone()).await?;
                let workspace = if let Some((slots, checkout)) = checkout {
                    let path = owned
                        .cgroup_path()
                        .context("managed workspace preparation has no cgroup")?;
                    let helper = self.limits.prepare(&preparation_limits.sharing_cgroup(Some(path)))?;
                    let held = slots.prepare(checkout, &helper).await?;
                    self.limits.configure_owned(&owned, &payload_limits)?;
                    Some(held)
                } else {
                    None
                };
                self.worker
                    .launch(
                        &request,
                        &identity.lease_id,
                        Some(PreparedAssignment {
                            sandbox_id,
                            owned,
                            workspace,
                        }),
                    )
                    .await?;
                Ok(receipt)
            })
            .await
    }

    pub async fn recover(&self) -> Result<()> {
        for state in self.ledger.try_states().await? {
            let request = ProviderCleanupRequest {
                identity: state.identity,
                intent: state.intent,
            };
            if let ProviderCleanupResponse::Failed { message, .. } = self.cleanup_exact(&request, None).await {
                anyhow::bail!("recovering subprocess attempt failed: {message}");
            }
        }
        if let Some(slots) = &self.slots {
            slots.require_drained()?;
        }
        Ok(())
    }

    pub fn advertise(&self, client: async_nats::Client, capacity: u32, cancel: tokio_util::sync::CancellationToken) {
        let host = self.clone();
        let id = self.ledger.worker_id().clone();
        let counts = self.worker.active_lease_counter();
        let profile = crate::profile_for_backend(self.worker.config.isolation_backend);
        trogon_sandbox_protocol::spawn_heartbeat_loop(
            client,
            ProviderKind::Subprocess,
            id.clone(),
            trogon_sandbox_protocol::DEFAULT_HEARTBEAT_INTERVAL,
            cancel,
            move || {
                let host = host.clone();
                let mut heartbeat = crate::heartbeat::build_heartbeat(&id, capacity, counts(), &profile);
                heartbeat.dispatch_protocol = WorkerDispatchProtocol::TargetedV1;
                heartbeat.supports_lease_epoch = CapabilitySupport::Supported;
                async move {
                    if global_verifier().fresh_command_launch_fence().is_err()
                        || host.ledger.try_states().await.is_err()
                    {
                        heartbeat.capacity.max_concurrent_leases = 0;
                    }
                    heartbeat
                }
            },
        );
    }

    async fn cleanup_exact(
        &self,
        request: &ProviderCleanupRequest,
        tenant: Option<&TenantId>,
    ) -> ProviderCleanupResponse {
        self.ledger
            .cleanup(request, tenant, |state| async move { self.retire(state).await })
            .await
    }

    async fn retire(&self, state: CleanupState) -> Result<()> {
        let Some(receipt) = state.receipt else {
            // A payload can enter its cgroup only after the backend receipt has been persisted.
            if let Some(slots) = &self.slots {
                slots.require_unclaimed(&state.identity)?;
            }
            return Ok(());
        };
        let lease = &state.identity.lease_id;
        let _gate = self.worker.authority_gate(lease).lock_owned().await;
        let active = self
            .worker
            .active
            .lock()
            .await
            .get(lease.as_str())
            .filter(|active| active.assignment.as_ref() == Some(&receipt.sandbox_id))
            .cloned();
        if let Some(active) = active {
            active.stop.cancel();
            tokio::time::timeout(CANCEL_CONFIRMATION_TIMEOUT, active.completed.cancelled()).await?;
        }
        let cgroup = CgroupReceipt::decode(&receipt.sandbox_id)?;
        if let Some(guard) = cgroup.reopen(self.root()?)? {
            tokio::time::timeout(CANCEL_CONFIRMATION_TIMEOUT, guard.release()).await?;
        }
        if let Some(slots) = &self.slots {
            let slots = slots.clone();
            tokio::task::spawn_blocking(move || slots.release(&state.identity, state.tenant.as_ref())).await??;
        }
        Ok(())
    }
}

#[async_trait]
impl TargetedHost for TargetedSubprocess {
    const PROVIDER: ProviderKind = ProviderKind::Subprocess;
    type Error = SubprocessDispatchError;

    fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        Some(&self.ledger)
    }

    async fn dispatch(&self, payload: ProviderDispatchPayload) -> Result<ProviderLease, Self::Error> {
        Ok(self.launch_assigned(payload).await?)
    }

    async fn cleanup(&self, request: &ProviderCleanupRequest, tenant: &TenantId) -> ProviderCleanupResponse {
        self.cleanup_exact(request, Some(tenant)).await
    }
}
