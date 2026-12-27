use std::collections::HashMap;
use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use tokio::sync::{Mutex, OwnedSemaphorePermit, RwLock, Semaphore};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{
    CancelIntent, LeaseAttemptIdentity, LeaseId, ProviderCleanupRequest, ProviderCleanupResponse,
    ProviderDispatchPayload, ProviderKind, ProviderLease, SandboxId, TenantId, WorkerHeartbeat,
};
use trogon_sandbox_darwin_runtime::{DarwinLease, DarwinRuntime, GuestControl};
use trogon_sandbox_protocol::{AttemptLedger, AttemptPhase, VerbScope, subjects};
use trogon_sandbox_workspace_slots::SlotMountGuard;

use crate::workspace_slots::WorkspaceSlots;

pub struct Held {
    pub operations: RwLock<()>,
    pub can_capture: bool,
    pub application_ports: Option<Vec<trogon_sandbox_contract::Port>>,
    identity: LeaseAttemptIdentity,
    tenant: TenantId,
    deadline: Option<Instant>,
    pub stop: CancellationToken,
    lease: Mutex<Option<DarwinLease>>,
    _workspace: Option<SlotMountGuard>,
    _capacity: OwnedSemaphorePermit,
}

impl Held {
    pub async fn snapshot(&self, name: &str) -> Result<trogon_sandbox_contract::NativeSnapshotReceipt> {
        ensure!(!self.stop.is_cancelled(), "lease is closing");
        self.lease
            .lock()
            .await
            .as_mut()
            .context("guest is unavailable")?
            .snapshot(name)
            .await
    }
    pub async fn control(&self) -> Option<GuestControl> {
        self.lease.lock().await.as_ref().map(|lease| lease.control().clone())
    }

    fn matches(&self, scope: &VerbScope) -> bool {
        scope.tenant == self.tenant
            && scope.lease_id == self.identity.lease_id
            && scope.worker_id.as_ref() == Some(&self.identity.target.worker_id)
            && scope.attempt_id.as_ref() == Some(&self.identity.target.attempt_id)
            && scope.epoch == self.identity.target.epoch
    }
}

pub struct Assignments {
    runtime: DarwinRuntime,
    pub ledger: Arc<AttemptLedger>,
    pub signer: Option<trogon_sandbox_protocol::terminal_receipt::TerminalSigner>,
    capacity: Arc<Semaphore>,
    max_leases: NonZeroU16,
    active: Mutex<HashMap<LeaseId, Arc<Held>>>,
    workspace_slots: Option<WorkspaceSlots>,
    pub shutdown: CancellationToken,
}

impl Assignments {
    pub fn new(
        runtime: DarwinRuntime,
        ledger: Arc<AttemptLedger>,
        max_leases: NonZeroU16,
        signer: Option<trogon_sandbox_protocol::terminal_receipt::TerminalSigner>,
        workspace_slots: Option<WorkspaceSlots>,
    ) -> Arc<Self> {
        Arc::new(Self {
            runtime,
            ledger,
            signer,
            capacity: Arc::new(Semaphore::new(usize::from(max_leases.get()))),
            max_leases,
            active: Mutex::default(),
            workspace_slots,
            shutdown: CancellationToken::new(),
        })
    }

    pub fn supports_file_ops(&self) -> bool {
        self.runtime.supports_file_ops()
    }

    pub fn heartbeat(&self) -> WorkerHeartbeat {
        crate::profile::heartbeat(
            self.runtime.guest(),
            self.runtime.boot_profile(),
            crate::profile::GuestFeatures {
                cold_snapshots: self.runtime.supports_cold_snapshots(),
                file_ops: self.supports_file_ops(),
                cpu_time_limit: self.runtime.enforces_cpu_time_limit(),
                application_preview: self.runtime.supports_application_preview(),
            },
            self.ledger.worker_id().clone(),
            self.max_leases.get(),
            self.capacity.available_permits(),
        )
    }

    pub async fn held(&self, scope: &VerbScope) -> Option<Arc<Held>> {
        self.active
            .lock()
            .await
            .get(&scope.lease_id)
            .filter(|held| held.matches(scope))
            .cloned()
    }

    pub async fn launch(&self, dispatch: ProviderDispatchPayload) -> Result<ProviderLease> {
        let target = dispatch
            .target
            .clone()
            .context("Darwin dispatch requires a worker assignment")?;
        let identity = LeaseAttemptIdentity {
            provider: ProviderKind::DarwinVm,
            lease_id: dispatch.lease_id.clone(),
            target,
        };
        ensure!(
            dispatch
                .request
                .spec
                .platform()
                .guest
                .is_some_and(|target| target.matches(self.runtime.guest())),
            "guest target does not match this worker"
        );
        // Refused before the attempt is recorded or anything is launched, so a lease that asks for a runtime binding
        // never runs without it.
        trogon_sandbox_protocol::reject_unsupported_vault_binding(&dispatch.request.spec, &self.heartbeat().profile)?;
        self.ledger
            .dispatch(&identity, &dispatch.request.tenant, || async {
                if self.signer.is_some() && identity.target.epoch.is_some() {
                    self.ledger
                        .register_terminal_owner(&trogon_sandbox_protocol::terminal_receipt::TerminalQuery {
                            tenant: dispatch.request.tenant.clone(),
                            identity: identity.clone(),
                        })
                        .await?;
                }
                let cap = self
                    .capacity
                    .clone()
                    .try_acquire_owned()
                    .context("Darwin worker is full")?;
                let mut workspace = match &self.workspace_slots {
                    Some(slots) => slots.hold(&dispatch.request).await?,
                    None => None,
                };
                let index = workspace.as_mut().and_then(SlotMountGuard::take_index_witness);
                let bounded = !dispatch.request.spec.no_ttl().is_unbounded();
                let deadline =
                    bounded.then(|| Instant::now() + Duration::from_secs(u64::from(dispatch.request.ttl_seconds)));
                let held = Arc::new(Held {
                    operations: RwLock::new(()),
                    application_ports: self
                        .runtime
                        .supports_application_preview()
                        .then(|| dispatch.request.spec.exposed_ports().to_vec()),
                    can_capture: self.runtime.supports_cold_snapshots()
                        && trogon_sandbox_contract::DarwinGuestRelays::requested_by(&dispatch.request).is_none()
                        && dispatch
                            .request
                            .spec
                            .platform()
                            .guest
                            .is_none_or(|guest| guest.accelerator.is_none()),
                    identity: identity.clone(),
                    tenant: dispatch.request.tenant.clone(),
                    deadline,
                    stop: self.shutdown.child_token(),
                    lease: Mutex::new(None),
                    _workspace: workspace,
                    _capacity: cap,
                });
                let receipt = ProviderLease {
                    sandbox_id: SandboxId::new(identity.target.attempt_id.as_str())?,
                    worker_id: Some(identity.target.worker_id.clone()),
                    attempt_id: Some(identity.target.attempt_id.clone()),
                    epoch: identity.target.epoch,
                    evidence_subject: subjects::evidence_subject(&identity.lease_id),
                };
                {
                    let mut active = self.active.lock().await;
                    ensure!(
                        !active.contains_key(&identity.lease_id),
                        "lease already belongs to an active attempt"
                    );
                    active.insert(identity.lease_id.clone(), held.clone());
                }
                let launch = self
                    .runtime
                    .launch_workspace(&dispatch, &held.stop, index.as_ref())
                    .await;
                match launch {
                    Ok(lease) => {
                        *held.lease.lock().await = Some(lease);
                        Ok(receipt)
                    }
                    Err(error) => {
                        if let Some(reason) = error.downcast_ref::<trogon_sandbox_darwin_runtime::CpuStop>() {
                            self.record_cpu_stop(&held, *reason).await?;
                        }
                        self.active.lock().await.remove(&identity.lease_id);
                        Err(error)
                    }
                }
            })
            .await
    }

    pub async fn cleanup(
        &self,
        request: &ProviderCleanupRequest,
        tenant: Option<&TenantId>,
    ) -> ProviderCleanupResponse {
        let held = self
            .active
            .lock()
            .await
            .get(&request.identity.lease_id)
            .filter(|held| held.identity == request.identity && tenant.is_none_or(|tenant| &held.tenant == tenant))
            .cloned();
        if let Some(held) = held {
            held.stop.cancel();
        }
        let response = self
            .ledger
            .cleanup(request, tenant, |state| async move {
                let held = self
                    .active
                    .lock()
                    .await
                    .get(&state.identity.lease_id)
                    .filter(|held| held.identity == state.identity)
                    .cloned();
                if let Some(held) = held {
                    held.stop.cancel();
                    if let Some(lease) = held.lease.lock().await.as_mut() {
                        if let Some(reason) = lease.cpu_stop() {
                            self.record_cpu_stop(&held, reason).await?;
                        }
                        lease.stop().await?;
                    }
                }
                Ok::<(), anyhow::Error>(())
            })
            .await;
        if matches!(response, ProviderCleanupResponse::Cleaned { .. }) {
            let mut active = self.active.lock().await;
            if active
                .get(&request.identity.lease_id)
                .is_some_and(|held| held.identity == request.identity)
            {
                active.remove(&request.identity.lease_id);
            }
        }
        response
    }

    pub async fn delete_snapshot(
        &self,
        request: &trogon_sandbox_contract::NativeSnapshotDeleteRequest,
    ) -> Result<bool> {
        self.runtime
            .delete_snapshot(&request.tenant, &request.reference, self.ledger.worker_id())
            .await
    }

    pub async fn expire_snapshots(&self) -> Result<()> {
        self.runtime.expire_snapshots().await
    }

    async fn clean(&self, identity: LeaseAttemptIdentity, intent: CancelIntent) -> Result<()> {
        if let ProviderCleanupResponse::Failed { message, .. } =
            self.cleanup(&ProviderCleanupRequest { identity, intent }, None).await
        {
            anyhow::bail!("Darwin cleanup failed: {message}");
        }
        Ok(())
    }

    async fn record_cpu_stop(&self, held: &Held, reason: trogon_sandbox_darwin_runtime::CpuStop) -> Result<()> {
        if self.signer.is_some() && held.identity.target.epoch.is_some() {
            self.ledger
                .record_cpu_stop(
                    &trogon_sandbox_protocol::terminal_receipt::TerminalQuery {
                        tenant: held.tenant.clone(),
                        identity: held.identity.clone(),
                    },
                    match reason {
                        trogon_sandbox_darwin_runtime::CpuStop::Exhausted => {
                            trogon_sandbox_protocol::terminal_receipt::TerminalReason::CpuExhausted
                        }
                        trogon_sandbox_darwin_runtime::CpuStop::AccountingLost => {
                            trogon_sandbox_protocol::terminal_receipt::TerminalReason::CpuAccountingLost
                        }
                    },
                )
                .await?;
        }
        Ok(())
    }

    pub async fn expire(&self) -> Result<()> {
        let active: Vec<_> = self.active.lock().await.values().cloned().collect();
        for held in active {
            let cpu_ended = held
                .lease
                .lock()
                .await
                .as_ref()
                .is_some_and(DarwinLease::cpu_cleanup_required);
            if held.stop.is_cancelled() || held.deadline.is_some_and(|end| end <= Instant::now()) || cpu_ended {
                self.clean(held.identity.clone(), CancelIntent::Release).await?;
            }
        }
        Ok(())
    }

    pub async fn cleanup_all(&self) -> Result<()> {
        for state in self.ledger.try_states().await? {
            if state.phase != AttemptPhase::Cleaned {
                self.clean(state.identity, state.intent).await?;
            }
        }
        Ok(())
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod cpu_tests;
#[cfg(test)]
mod vault_binding_tests;
