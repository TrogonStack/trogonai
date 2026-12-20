use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;
use tokio::time::{sleep, timeout};
use trogon_sandbox_contract::{
    CancelIntent, GuestArchitecture, GuestRuntime, LeaseAttemptIdentity, LeaseId, ProviderCapabilityProfile,
    ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind, ProviderLease, SandboxId,
    TenantId, WorkerId,
};
use trogon_sandbox_protocol::{
    AttemptLedger, AttemptLedgerError, AttemptPhase, CleanupState, DOCKER_SANDBOXES_DELETE_CONFIRMATION_TIMEOUT,
    VerbScope, subjects,
};

use crate::ProviderError;
use crate::api::{ApiError, CloudApi, CreateRequest, Sandbox, SandboxId as DockerId, SandboxIdentity, SandboxStatus};
use crate::constants::{DEFAULT_WORKING_DIR, POLL_INTERVAL};
use crate::profile::capability_profile;
use crate::spec::prepare_create;

pub struct DockerSandboxesProvider {
    pub(crate) api: CloudApi,
    pub(crate) ledger: Arc<AttemptLedger>,
    boot_timeout: Duration,
    pub(crate) max_leases: u32,
    guest_architecture: Option<GuestArchitecture>,
    allocations: Mutex<HashMap<LeaseId, Allocation>>,
}

struct Allocation {
    identity: LeaseAttemptIdentity,
    ready: Option<ReadyLease>,
}

#[derive(Clone)]
pub(crate) struct ReadyLease {
    pub(crate) identity: LeaseAttemptIdentity,
    pub(crate) id: DockerId,
    pub(crate) cwd: String,
    pub(crate) env: BTreeMap<String, String>,
}

impl DockerSandboxesProvider {
    pub fn new(
        api: CloudApi,
        state_dir: &Path,
        worker_id: Option<WorkerId>,
        max_leases: u32,
        boot_timeout: Duration,
    ) -> Result<Self, ProviderError> {
        if max_leases == 0 || boot_timeout.is_zero() {
            return Err(ProviderError::Unsupported("capacity and boot timeout must be positive"));
        }
        std::fs::create_dir_all(state_dir)?;
        #[cfg(unix)]
        std::fs::set_permissions(state_dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        crate::state_custody::bind(state_dir, api.owner_fingerprint())?;
        let ledger = AttemptLedger::open(state_dir.join("dispatch.db"), ProviderKind::DockerSandboxes, worker_id)?;
        Ok(Self {
            api,
            ledger: Arc::new(ledger),
            boot_timeout,
            max_leases,
            guest_architecture: None,
            allocations: Mutex::new(HashMap::new()),
        })
    }

    /// The architecture every sandbox is created with and the worker advertises. `None` lets Docker choose and
    /// advertises none.
    pub fn with_guest_architecture(mut self, guest_architecture: Option<GuestArchitecture>) -> Self {
        self.guest_architecture = guest_architecture;
        self
    }

    pub fn worker_id(&self) -> &WorkerId {
        self.ledger.worker_id()
    }

    pub fn profile(&self) -> ProviderCapabilityProfile {
        let mut profile = capability_profile(self.max_leases);
        profile.placement.guest = self.guest_architecture.map(GuestRuntime::native_linux);
        profile
    }

    pub async fn lease_dispatch(&self, dispatch: &ProviderDispatchPayload) -> Result<ProviderLease, ProviderError> {
        let target = dispatch
            .target
            .as_ref()
            .filter(|target| target.epoch.is_some())
            .ok_or(ProviderError::NoTarget)?;
        if !dispatch.resolved_drives.is_empty() {
            return Err(ProviderError::Unsupported("resolved drives are unavailable"));
        }
        let create = prepare_create(&dispatch.request, &self.profile())?;
        let identity = LeaseAttemptIdentity {
            lease_id: dispatch.lease_id.clone(),
            provider: ProviderKind::DockerSandboxes,
            target: target.clone(),
        };
        let tenant = &dispatch.request.tenant;
        let result = self
            .ledger
            .dispatch_with_deferred_start(&identity, tenant, || self.allocate(&identity, dispatch, &create))
            .await;
        if let Err(error) = &result {
            let cleanup = ProviderCleanupRequest {
                identity: identity.clone(),
                intent: CancelIntent::Purge,
            };
            match error {
                ProviderError::Capacity
                | ProviderError::DifferentAttempt
                | ProviderError::CreateRejected(_)
                | ProviderError::CreateCancelled => {
                    let reply = self
                        .ledger
                        .cleanup(&cleanup, Some(tenant), |_| async {
                            Ok::<_, std::convert::Infallible>(())
                        })
                        .await;
                    self.forget(&identity).await;
                    if !matches!(reply, ProviderCleanupResponse::Cleaned { .. }) {
                        tracing::warn!("could not close an unallocated Docker Sandboxes attempt");
                    }
                }
                ProviderError::BootFailed
                | ProviderError::BootTimedOut
                | ProviderError::Api(_)
                | ProviderError::SandboxId(_)
                | ProviderError::AmbiguousCreate => {
                    let reply = self.cleanup(&cleanup, Some(tenant)).await;
                    if !matches!(reply, ProviderCleanupResponse::Cleaned { .. }) {
                        tracing::warn!("Docker Sandboxes allocation cleanup is still pending");
                    }
                }
                _ => {}
            }
        }
        result
    }

    async fn allocate(
        &self,
        identity: &LeaseAttemptIdentity,
        dispatch: &ProviderDispatchPayload,
        create: &CreateRequest,
    ) -> Result<ProviderLease, ProviderError> {
        {
            let mut allocations = self.allocations.lock().await;
            if allocations.contains_key(&identity.lease_id) {
                return Err(ProviderError::DifferentAttempt);
            }
            if allocations.len() >= self.max_leases as usize {
                return Err(ProviderError::Capacity);
            }
            allocations.insert(
                identity.lease_id.clone(),
                Allocation {
                    identity: identity.clone(),
                    ready: None,
                },
            );
        }
        let owner = sandbox_identity(identity, &dispatch.request.tenant)?;
        let (receipt, id) = timeout(self.boot_timeout, self.create_and_wait(identity, &owner, create))
            .await
            .map_err(|_| ProviderError::BootTimedOut)??;
        let spec = &dispatch.request.spec;
        let mut allocations = self.allocations.lock().await;
        let allocation = allocations
            .get_mut(&identity.lease_id)
            .filter(|allocation| allocation.identity == *identity)
            .ok_or(AttemptLedgerError::ReceiptMismatch)?;
        allocation.ready = Some(ReadyLease {
            identity: identity.clone(),
            id,
            cwd: spec.working_dir().unwrap_or(DEFAULT_WORKING_DIR).to_owned(),
            env: spec.env().clone(),
        });
        Ok(receipt)
    }

    async fn create_and_wait(
        &self,
        identity: &LeaseAttemptIdentity,
        owner: &SandboxIdentity,
        create: &CreateRequest,
    ) -> Result<(ProviderLease, DockerId), ProviderError> {
        self.ledger
            .start_allocation(identity)
            .await
            .map_err(|error| match error {
                AttemptLedgerError::CancelledDuringAllocation => ProviderError::CreateCancelled,
                error => error.into(),
            })?;
        let sandbox = match self.api.create(owner, create).await {
            Ok(sandbox) => sandbox,
            Err(error) if !error.create_may_have_succeeded() => return Err(ProviderError::CreateRejected(error)),
            Err(_) => self.wait_for_find(identity, owner).await?,
        };
        let receipt = backend_receipt(identity, &sandbox.id)?;
        self.ledger.record_backend_receipt(identity, receipt.clone()).await?;
        let id = sandbox.id.clone();
        self.wait_for_running(identity, sandbox).await?;
        Ok((receipt, id))
    }

    async fn ensure_starting(&self, identity: &LeaseAttemptIdentity) -> Result<(), ProviderError> {
        if self
            .ledger
            .authority_state(identity)
            .await?
            .is_none_or(|state| state.phase != AttemptPhase::Starting)
        {
            return Err(AttemptLedgerError::CancelledDuringAllocation.into());
        }
        Ok(())
    }

    async fn wait_for_find(
        &self,
        identity: &LeaseAttemptIdentity,
        owner: &SandboxIdentity,
    ) -> Result<Sandbox, ProviderError> {
        loop {
            self.ensure_starting(identity).await?;
            if let Some(sandbox) = self.api.find(owner).await? {
                return Ok(sandbox);
            }
            sleep(POLL_INTERVAL).await;
        }
    }

    async fn wait_for_running(
        &self,
        identity: &LeaseAttemptIdentity,
        mut sandbox: Sandbox,
    ) -> Result<(), ProviderError> {
        loop {
            self.ensure_starting(identity).await?;
            match sandbox.status {
                SandboxStatus::Running => match self.api.validate_exec_endpoint(&sandbox) {
                    Ok(()) => return Ok(()),
                    Err(ApiError::NotReady) => {}
                    Err(error) => return Err(error.into()),
                },
                SandboxStatus::Creating | SandboxStatus::Starting => {}
                _ => return Err(ProviderError::BootFailed),
            }
            sleep(POLL_INTERVAL).await;
            sandbox = self.api.get(&sandbox.id).await?.ok_or(ProviderError::BootFailed)?;
        }
    }

    pub async fn cleanup(
        &self,
        request: &ProviderCleanupRequest,
        tenant: Option<&TenantId>,
    ) -> ProviderCleanupResponse {
        let reply = self
            .ledger
            .cleanup(request, tenant, |state| async move { self.dispose(&state).await })
            .await;
        if matches!(reply, ProviderCleanupResponse::Cleaned { .. }) {
            self.forget(&request.identity).await;
        }
        reply
    }

    async fn dispose(&self, state: &CleanupState) -> Result<(), ProviderError> {
        if state.backend_cleaned || !state.allocation_started {
            return Ok(());
        }
        let id = match &state.receipt {
            Some(receipt) => DockerId::new(receipt.sandbox_id.as_str())?,
            None => {
                let tenant = state.tenant.as_ref().ok_or(ProviderError::AmbiguousCreate)?;
                let owner = sandbox_identity(&state.identity, tenant)?;
                // Docker can still finish an accepted create after the caller stops waiting.
                let sandbox = self.api.find(&owner).await?.ok_or(ProviderError::AmbiguousCreate)?;
                self.ledger
                    .record_backend_receipt(&state.identity, backend_receipt(&state.identity, &sandbox.id)?)
                    .await?;
                sandbox.id
            }
        };
        self.delete_confirmed(&id).await
    }

    async fn forget(&self, identity: &LeaseAttemptIdentity) {
        let mut allocations = self.allocations.lock().await;
        if allocations
            .get(&identity.lease_id)
            .is_some_and(|allocation| allocation.identity == *identity)
        {
            allocations.remove(&identity.lease_id);
        }
    }

    async fn delete_confirmed(&self, id: &DockerId) -> Result<(), ProviderError> {
        timeout(DOCKER_SANDBOXES_DELETE_CONFIRMATION_TIMEOUT, async {
            loop {
                if self.api.delete(id).await? {
                    return Ok(());
                }
                sleep(POLL_INTERVAL).await;
            }
        })
        .await
        .map_err(|_| ProviderError::DeletionUnconfirmed)?
    }

    pub async fn recover(&self) -> Result<(), ProviderError> {
        if self.recover_existing_attempts().await?.is_empty() {
            Ok(())
        } else {
            Err(ProviderError::CleanupUnconfirmed)
        }
    }

    pub(crate) async fn recover_existing_attempts(&self) -> Result<Vec<LeaseAttemptIdentity>, ProviderError> {
        let states = self.ledger.try_states().await?;
        let candidates = {
            let mut allocations = self.allocations.lock().await;
            let mut candidates = Vec::new();
            for state in states.into_iter().filter(|state| !state.backend_cleaned) {
                if state.allocation_started {
                    allocations.insert(
                        state.identity.lease_id.clone(),
                        Allocation {
                            identity: state.identity.clone(),
                            ready: None,
                        },
                    );
                }
                candidates.push(state.identity);
            }
            candidates
        };
        self.retry_recovery(&candidates).await
    }

    pub(crate) async fn retry_recovery(
        &self,
        candidates: &[LeaseAttemptIdentity],
    ) -> Result<Vec<LeaseAttemptIdentity>, ProviderError> {
        let mut pending = Vec::new();
        for identity in candidates {
            if let Err(error) = self.recover_attempt(identity).await {
                if matches!(error, ProviderError::Ledger(_)) {
                    return Err(error);
                }
                tracing::warn!(%error, "Docker Sandboxes recovery left a pending attempt");
                pending.push(identity.clone());
            }
        }
        Ok(pending)
    }

    async fn recover_attempt(&self, identity: &LeaseAttemptIdentity) -> Result<(), ProviderError> {
        let Some(state) = self.ledger.authority_state(identity).await? else {
            self.forget(identity).await;
            return Ok(());
        };
        if state.backend_cleaned {
            self.forget(identity).await;
            return Ok(());
        }
        if !state.allocation_started {
            let request = ProviderCleanupRequest {
                identity: identity.clone(),
                intent: state.intent,
            };
            return match self.cleanup(&request, state.tenant.as_ref()).await {
                ProviderCleanupResponse::Cleaned { .. } => Ok(()),
                _ => Err(ProviderError::CleanupUnconfirmed),
            };
        }
        timeout(
            DOCKER_SANDBOXES_DELETE_CONFIRMATION_TIMEOUT,
            self.ledger
                .teardown_lost_attempt(identity, |state| async move { self.dispose(&state).await }),
        )
        .await
        .map_err(|_| ProviderError::DeletionUnconfirmed)??;
        self.forget(identity).await;
        Ok(())
    }

    pub(crate) async fn retire_command_lease(&self, lease: &ReadyLease) -> Result<(), ProviderError> {
        timeout(
            DOCKER_SANDBOXES_DELETE_CONFIRMATION_TIMEOUT,
            self.ledger
                .teardown_lost_attempt(&lease.identity, |_| self.delete_confirmed(&lease.id)),
        )
        .await
        .map_err(|_| ProviderError::DeletionUnconfirmed)??;
        self.forget(&lease.identity).await;
        Ok(())
    }

    pub(crate) async fn current_leases(&self) -> u32 {
        let allocated = u32::try_from(self.allocations.lock().await.len()).unwrap_or(u32::MAX);
        match self.ledger.try_states().await {
            Ok(states) => u32::try_from(
                states
                    .iter()
                    .filter(|state| state.allocation_started && !state.backend_cleaned)
                    .count(),
            )
            .unwrap_or(u32::MAX)
            .max(allocated),
            Err(error) => {
                tracing::warn!(%error, "Docker Sandboxes capacity is unavailable");
                self.max_leases
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn owns(&self, lease: &LeaseId) -> bool {
        self.allocations.lock().await.contains_key(lease)
    }

    pub(crate) async fn assigned_operation(&self, scope: &VerbScope) -> Result<LeaseAttemptIdentity, ProviderError> {
        let identity = self
            .allocations
            .lock()
            .await
            .get(&scope.lease_id)
            .map(|allocation| allocation.identity.clone())
            .ok_or(ProviderError::NotRunning)?;
        if scope.worker_id.as_ref() != Some(&identity.target.worker_id)
            || scope.attempt_id.as_ref() != Some(&identity.target.attempt_id)
            || scope.epoch != identity.target.epoch
            || self
                .ledger
                .authority_state(&identity)
                .await?
                .is_none_or(|state| state.tenant.as_ref() != Some(&scope.tenant))
        {
            return Err(ProviderError::OperationScope);
        }
        Ok(identity)
    }

    pub(crate) async fn ready_lease(&self, identity: &LeaseAttemptIdentity) -> Result<ReadyLease, ProviderError> {
        let ready = self
            .allocations
            .lock()
            .await
            .get(&identity.lease_id)
            .filter(|allocation| allocation.identity == *identity)
            .and_then(|allocation| allocation.ready.clone())
            .ok_or(ProviderError::NotRunning)?;
        if self
            .ledger
            .authority_state(&ready.identity)
            .await?
            .is_none_or(|state| state.phase != AttemptPhase::Ready)
        {
            return Err(ProviderError::NotRunning);
        }
        Ok(ready)
    }
}

fn backend_receipt(identity: &LeaseAttemptIdentity, id: &DockerId) -> Result<ProviderLease, ProviderError> {
    Ok(ProviderLease {
        sandbox_id: SandboxId::new(id.as_str())?,
        evidence_subject: subjects::evidence_subject(&identity.lease_id),
        worker_id: Some(identity.target.worker_id.clone()),
        attempt_id: Some(identity.target.attempt_id.clone()),
        epoch: identity.target.epoch,
    })
}

fn sandbox_identity(identity: &LeaseAttemptIdentity, tenant: &TenantId) -> Result<SandboxIdentity, ProviderError> {
    let target = &identity.target;
    let epoch = target.epoch.ok_or(ProviderError::NoTarget)?;
    let worker = target.worker_id.as_str();
    let attempt = target.attempt_id.as_str();
    let attempt = format!("{}:{worker}{}:{attempt}:{epoch}", worker.len(), attempt.len());
    Ok(SandboxIdentity::new(
        tenant.as_str(),
        identity.lease_id.as_str(),
        &attempt,
    ))
}

#[cfg(test)]
mod tests;
