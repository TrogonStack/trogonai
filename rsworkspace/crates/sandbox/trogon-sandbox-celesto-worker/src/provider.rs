pub(crate) mod evidence;
#[cfg(test)]
mod tests;
mod validation;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use reqwest::StatusCode;
use tokio::sync::{Mutex, RwLock, watch};
use trogon_sandbox_contract::{
    CancelIntent, CommandOutput, LeaseAttemptIdentity, LeaseError, LeaseId, ProviderCleanupRequest,
    ProviderCleanupResponse, ProviderDispatchPayload, ProviderLease, RunCommandRequest, SandboxId, SandboxIdError,
    TenantId,
};
use trogon_sandbox_protocol::{AttemptLedger, AttemptLedgerError, AttemptPhase, LedgerFailure, VerbScope, subjects};

use crate::api::{ApiError, CelestoApi, Computer, ComputerId, ComputerStatus};
use crate::{CelestoConfig, PROVIDER, exec};
use evidence::{EvidenceError, EvidenceStore, request_json};

const LIFECYCLE_TIMEOUT: Duration = Duration::from_secs(90);
const POLL_INTERVAL: Duration = Duration::from_millis(750);

fn transition_confirmation_error(effect_observed: bool, error: ProviderError) -> ProviderError {
    if effect_observed && matches!(&error, ProviderError::Api(_) | ProviderError::Deadline) {
        return ProviderError::TransitionUnconfirmed;
    }
    error
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ProviderError {
    #[error(transparent)]
    Api(#[from] ApiError),
    #[error(transparent)]
    Ledger(#[from] AttemptLedgerError),
    #[error(transparent)]
    Evidence(#[from] EvidenceError),
    #[error("invalid Celesto sandbox ID")]
    SandboxId(#[from] SandboxIdError),
    #[error("{0}")]
    Rejected(&'static str),
    #[error("lease is not held by the Celesto worker")]
    NotHeld,
    #[error("provider receipt belongs to a different assignment")]
    AssignmentMismatch,
    #[error("Celesto returned a computer with different launch settings")]
    WrongSettings,
    #[error("Celesto computer did not reach the requested state")]
    Lifecycle,
    #[error("Celesto allocation has no exact computer receipt and needs operator reconciliation")]
    UnboundAllocation,
    #[error(
        "Celesto create outcome is unconfirmed for idempotency key {idempotency_key}; exact computer ownership needs operator reconciliation using the worker's durable evidence"
    )]
    UnconfirmedCreate { idempotency_key: String },
    #[error("Celesto hid the exact computer without confirming deletion")]
    UnconfirmedDeletion,
    #[allow(dead_code)]
    #[error("Celesto accepted the lifecycle transition but its resulting state was not confirmed")]
    TransitionUnconfirmed,
    #[error("Celesto worker is shutting down and no longer accepts placements")]
    PlacementClosed,
    #[error("lease already has an active Celesto placement")]
    LeaseAlreadyActive,
    #[error("Celesto worker capacity is full")]
    Capacity,
    #[error("Celesto worker requires targeted dispatch")]
    Untargeted,
    #[error("Celesto operation is not signed for the held assignment")]
    Unauthorized,
    #[error("Celesto lifecycle operation did not settle before its deadline")]
    Deadline,
}

impl LedgerFailure for ProviderError {
    fn ledger_failure(&self) -> Option<&AttemptLedgerError> {
        match self {
            Self::Ledger(error) => Some(error),
            _ => None,
        }
    }
}

impl ProviderError {
    pub(crate) fn is_transition_unconfirmed(&self) -> bool {
        matches!(self, Self::TransitionUnconfirmed)
    }

    pub(crate) fn denial(&self, lease: &LeaseId) -> LeaseError {
        match self {
            Self::Rejected(reason) => LeaseError::InvalidSpec {
                reason: (*reason).to_owned(),
            },
            Self::NotHeld => LeaseError::LeaseNotFound {
                lease_id: lease.clone(),
            },
            Self::Unauthorized => LeaseError::Unauthorized {
                reason: self.to_string(),
            },
            Self::TransitionUnconfirmed => LeaseError::Backend {
                message: self.to_string(),
            },
            _ => LeaseError::Backend {
                message: self.to_string(),
            },
        }
    }
}

struct ActiveLease {
    assignment: LeaseAttemptIdentity,
    tenant: TenantId,
    computer: ComputerId,
    cwd: Option<String>,
    dormancy: Option<(u64, bool)>,
    closing: bool,
}

type LeaseSlot = Arc<Mutex<Option<ActiveLease>>>;

pub(crate) struct Provider {
    api: CelestoApi,
    pub(crate) config: CelestoConfig,
    pub(crate) ledger: Arc<AttemptLedger>,
    active: RwLock<HashMap<LeaseId, LeaseSlot>>,
    placement: Mutex<()>,
    evidence: Mutex<EvidenceStore>,
    closed: watch::Sender<bool>,
}

impl Provider {
    pub(crate) fn new(api: CelestoApi, config: CelestoConfig) -> anyhow::Result<Self> {
        config.validate()?;
        let ledger = AttemptLedger::open(
            config.state_dir.join("dispatch.sqlite"),
            PROVIDER,
            config.worker_id.clone(),
        )?;
        let evidence = EvidenceStore::open(config.state_dir.join("evidence"))?;
        let (closed, _) = watch::channel(false);
        Ok(Self {
            api,
            config,
            ledger: Arc::new(ledger),
            active: RwLock::new(HashMap::new()),
            placement: Mutex::new(()),
            evidence: Mutex::new(evidence),
            closed,
        })
    }

    /// Stops new placements and waits for an allocation already in flight to
    /// persist its create outcome. Safe to call more than once.
    pub(crate) async fn close_placement(&self) {
        self.closed.send_replace(true);
        let _placement = self.placement.lock().await;
    }

    fn placement_closed(&self) -> bool {
        *self.closed.borrow()
    }

    async fn wait_until_closed(&self) {
        let mut closed = self.closed.subscribe();
        if *closed.borrow() {
            return;
        }
        while closed.changed().await.is_ok() {
            if *closed.borrow() {
                return;
            }
        }
    }

    pub(crate) async fn capacity_used(&self) -> Result<u32, AttemptLedgerError> {
        let count = self
            .ledger
            .try_states()
            .await?
            .into_iter()
            .filter(|state| state.allocation_started && !state.backend_cleaned)
            .count();
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }

    pub(crate) async fn holds(&self, lease: &LeaseId) -> bool {
        let Some(slot) = self.slot(lease).await else {
            return false;
        };
        let active = slot.lock().await;
        active.as_ref().is_some_and(|active| !active.closing)
    }

    async fn slot(&self, lease: &LeaseId) -> Option<LeaseSlot> {
        self.active.read().await.get(lease).cloned()
    }

    pub(crate) async fn dispatch(&self, dispatch: ProviderDispatchPayload) -> Result<ProviderLease, ProviderError> {
        self.validate(&dispatch)?;
        let target = dispatch
            .target
            .filter(|target| target.epoch.is_some())
            .ok_or(ProviderError::Untargeted)?;
        let identity = LeaseAttemptIdentity {
            lease_id: dispatch.lease_id,
            provider: PROVIDER,
            target,
        };
        let tenant = dispatch.request.tenant;
        let _placement = self.placement.lock().await;
        if self.placement_closed() {
            return Err(ProviderError::PlacementClosed);
        }
        self.ensure_slot_available(&identity, &tenant).await?;
        let mut did_not_create = false;
        let result = self
            .ledger
            .dispatch(&identity, &tenant, || async {
                if self.placement_closed() {
                    did_not_create = true;
                    return Err(ProviderError::PlacementClosed);
                }
                if self.capacity_used().await? > self.config.max_leases {
                    did_not_create = true;
                    return Err(ProviderError::Capacity);
                }
                let key = format!("celesto-{}", identity.target.attempt_id.as_str());
                let request = match request_json(&CelestoApi::create_request(&self.config)) {
                    Ok(request) => request,
                    Err(error) => {
                        did_not_create = true;
                        return Err(error.into());
                    }
                };
                if let Err(error) = self.evidence.lock().await.begin_create(
                    &identity,
                    key.clone(),
                    request,
                    self.api.account_fingerprint(),
                ) {
                    did_not_create = true;
                    return Err(error.into());
                }
                let computer = match self.api.create(&self.config, &key).await {
                    Ok(computer) => computer,
                    Err(error) => {
                        did_not_create = error.definitely_refused_create();
                        let recorded = if did_not_create {
                            self.evidence.lock().await.create_refused(&identity)
                        } else {
                            self.evidence.lock().await.create_unconfirmed(&identity)
                        };
                        if let Err(evidence) = recorded {
                            tracing::error!(%evidence, "could not persist Celesto create outcome");
                        }
                        return Err(error.into());
                    }
                };
                if let Err(error) = self.evidence.lock().await.create_accepted(&identity, computer.as_str()) {
                    tracing::error!(%error, "could not persist Celesto create receipt evidence");
                }
                let receipt = ProviderLease {
                    sandbox_id: SandboxId::new(computer.as_str())?,
                    evidence_subject: subjects::evidence_subject(&identity.lease_id),
                    worker_id: None,
                    attempt_id: None,
                    epoch: identity.target.epoch,
                };
                // Only the create reply ties this computer to our attempt. Persist it before waiting for boot.
                if let Err(error) = self.ledger.record_backend_receipt(&identity, receipt.clone()).await {
                    if let Err(cleanup) = self.destroy(&identity, &computer).await {
                        tracing::error!(%cleanup, "Celesto computer deletion failed after a ledger write failure");
                    }
                    return Err(error.into());
                }
                if self.placement_closed() {
                    return Err(ProviderError::PlacementClosed);
                }
                let ready = tokio::select! {
                    ready = self.await_state(&computer, ComputerStatus::Running) => ready?,
                    _ = self.wait_until_closed() => return Err(ProviderError::PlacementClosed),
                };
                if self.placement_closed() {
                    return Err(ProviderError::PlacementClosed);
                }
                if !ready.matches(&self.config) {
                    return Err(ProviderError::WrongSettings);
                }
                let active = ActiveLease {
                    assignment: identity.clone(),
                    tenant: tenant.clone(),
                    computer: computer.clone(),
                    cwd: dispatch.request.spec.working_dir().map(str::to_owned),
                    dormancy: None,
                    closing: false,
                };
                if let Err(error) = self.install_active(active).await {
                    if let Err(cleanup) = self.destroy(&identity, &computer).await {
                        tracing::error!(%cleanup, "Celesto computer deletion failed after an active-slot conflict");
                    }
                    return Err(error);
                }
                Ok(receipt)
            })
            .await;

        if result.is_err() && did_not_create {
            let cleanup = ProviderCleanupRequest {
                identity: identity.clone(),
                intent: CancelIntent::Purge,
            };
            let reply = self
                .ledger
                .cleanup(&cleanup, Some(&tenant), |_| async {
                    Ok::<_, std::convert::Infallible>(())
                })
                .await;
            if let ProviderCleanupResponse::Failed { message, .. } = reply {
                tracing::warn!(%message, "Celesto rejected create but its ledger attempt did not close");
            }
            let mut evidence = self.evidence.lock().await;
            match evidence.create_was_refused(&identity) {
                Ok(true) => {
                    if let Err(error) = evidence.remove(&identity) {
                        tracing::warn!(%error, "could not remove Celesto refusal evidence");
                    }
                }
                Ok(false) => {}
                Err(error) => tracing::warn!(%error, "could not inspect Celesto create evidence"),
            }
        }
        result
    }

    #[allow(dead_code)]
    async fn ensure_slot_available(
        &self,
        identity: &LeaseAttemptIdentity,
        tenant: &TenantId,
    ) -> Result<(), ProviderError> {
        let Some(slot) = self.slot(&identity.lease_id).await else {
            return Ok(());
        };
        let active = slot.lock().await;
        if active
            .as_ref()
            .is_some_and(|active| &active.assignment != identity || &active.tenant != tenant)
        {
            return Err(ProviderError::LeaseAlreadyActive);
        }
        Ok(())
    }

    async fn install_active(&self, active: ActiveLease) -> Result<(), ProviderError> {
        let lease = active.assignment.lease_id.clone();
        let mut slots = self.active.write().await;
        if slots.contains_key(&lease) {
            return Err(ProviderError::LeaseAlreadyActive);
        }
        slots.insert(lease, Arc::new(Mutex::new(Some(active))));
        Ok(())
    }

    pub(crate) async fn cleanup(
        &self,
        request: &ProviderCleanupRequest,
        tenant: Option<&TenantId>,
    ) -> ProviderCleanupResponse {
        let identity = request.identity.clone();
        let reply = self
            .ledger
            .cleanup(request, tenant, |state| async move {
                if state.backend_cleaned {
                    return Ok(());
                }
                let mut receipt = state.receipt.clone();
                if receipt.is_none() {
                    let evidence = self.evidence.lock().await;
                    if evidence.create_was_refused(&state.identity)? {
                        return Ok(());
                    }
                    if let Some(computer) = evidence.accepted_computer(&state.identity)? {
                        let recovered = ProviderLease {
                            sandbox_id: SandboxId::new(&computer)?,
                            evidence_subject: subjects::evidence_subject(&state.identity.lease_id),
                            worker_id: None,
                            attempt_id: None,
                            epoch: state.identity.target.epoch,
                        };
                        drop(evidence);
                        self.ledger
                            .record_backend_receipt(&state.identity, recovered.clone())
                            .await?;
                        receipt = Some(recovered);
                    } else if let Some(create) = evidence.unconfirmed_create(&state.identity)? {
                        return Err(ProviderError::UnconfirmedCreate {
                            idempotency_key: create.idempotency_key.clone(),
                        });
                    } else {
                        return Err(ProviderError::UnboundAllocation);
                    }
                }
                let receipt = receipt.ok_or(ProviderError::UnboundAllocation)?;
                let computer = ComputerId::parse(receipt.sandbox_id.as_str())?;
                let lease = &state.identity.lease_id;
                if let Some(slot) = self.slot(lease).await {
                    {
                        let mut active = slot.lock().await;
                        if active.as_ref().is_some_and(|active| active.computer != computer) {
                            return Err(ProviderError::AssignmentMismatch);
                        }
                        if let Some(active) = active.as_mut() {
                            active.closing = true;
                        }
                    }
                    self.destroy(&state.identity, &computer).await?;
                    let mut active = slot.lock().await;
                    *active = None;
                    drop(active);
                    let mut slots = self.active.write().await;
                    if slots.get(lease).is_some_and(|current| Arc::ptr_eq(current, &slot)) {
                        slots.remove(lease);
                    }
                } else {
                    self.destroy(&state.identity, &computer).await?;
                }
                Ok(())
            })
            .await;
        if matches!(reply, ProviderCleanupResponse::Cleaned { .. })
            && let Err(error) = self.evidence.lock().await.remove(&identity)
        {
            tracing::warn!(%error, "could not remove Celesto cleanup evidence");
        }
        reply
    }

    pub(crate) async fn drain(&self) -> Result<bool, AttemptLedgerError> {
        let mut clean = true;
        for state in self.ledger.try_states().await? {
            if !state.allocation_started || state.backend_cleaned || state.phase == AttemptPhase::Cleaned {
                continue;
            }
            let request = ProviderCleanupRequest {
                identity: state.identity,
                intent: CancelIntent::Purge,
            };
            if let ProviderCleanupResponse::Failed { message, .. } = self.cleanup(&request, None).await {
                tracing::warn!(%message, attempt = %request.identity.target.attempt_id.as_str(), "Celesto cleanup remains pending");
                clean = false;
            }
        }
        Ok(clean)
    }

    pub(crate) async fn run(
        &self,
        request: &RunCommandRequest,
        scope: &VerbScope,
    ) -> Result<CommandOutput, ProviderError> {
        let slot = self.slot(&request.lease_id).await.ok_or(ProviderError::NotHeld)?;
        let (computer, command) = {
            let active = slot.lock().await;
            let lease = active.as_ref().ok_or(ProviderError::NotHeld)?;
            if lease.closing {
                return Err(ProviderError::NotHeld);
            }
            self.authorize(lease, scope).await?;
            let command = exec::command(request, lease.cwd.as_deref())?;
            (lease.computer.clone(), command)
        };
        let result = self.api.exec(&computer, &command, request.timeout_seconds).await?;
        Ok(exec::output(result, request.max_output_bytes))
    }

    pub(crate) async fn set_running(
        &self,
        lease: &LeaseId,
        scope: &VerbScope,
        running: bool,
        generation: Option<u64>,
    ) -> Result<(), ProviderError> {
        let slot = self.slot(lease).await.ok_or(ProviderError::NotHeld)?;
        let mut active = slot.lock().await;
        let active = active.as_mut().ok_or(ProviderError::NotHeld)?;
        self.authorize(active, scope).await?;
        // A wake completes its suspend generation. A delayed suspend cannot stop the guest again.
        let transition = generation.map(|generation| (generation, running));
        if transition.is_some_and(|next| active.dormancy.is_some_and(|last| next <= last)) {
            return Ok(());
        }
        self.transition(&active.computer, running)
            .await
            .inspect_err(|error| tracing::debug!(%error, running, "Celesto lifecycle transition did not settle"))?;
        if transition.is_some() {
            active.dormancy = transition;
        }
        Ok(())
    }

    async fn transition(&self, computer: &ComputerId, running: bool) -> Result<(), ProviderError> {
        tracing::debug!(running, "requesting Celesto lifecycle transition");
        let current = self.api.get(computer).await?.ok_or(ProviderError::Lifecycle)?.status;
        let expected = if running {
            ComputerStatus::Running
        } else {
            ComputerStatus::Stopped
        };
        if current == expected {
            return Ok(());
        }
        let effect_observed = match (current, running) {
            (ComputerStatus::Stopped | ComputerStatus::Restorable, true) | (ComputerStatus::Running, false) => {
                self.api.set_running(computer, running).await?;
                true
            }
            (ComputerStatus::Starting | ComputerStatus::Restoring, true) | (ComputerStatus::Stopping, false) => true,
            _ => return Err(ProviderError::Lifecycle),
        };
        if let Err(error) = self.await_state(computer, expected).await {
            return Err(transition_confirmation_error(effect_observed, error));
        }
        tracing::debug!(running, "Celesto lifecycle transition confirmed");
        Ok(())
    }

    async fn authorize(&self, lease: &ActiveLease, scope: &VerbScope) -> Result<(), ProviderError> {
        let identity = &lease.assignment;
        if scope.tenant != lease.tenant
            || scope.lease_id != identity.lease_id
            || scope.worker_id.as_ref() != Some(&identity.target.worker_id)
            || scope.attempt_id.as_ref() != Some(&identity.target.attempt_id)
            || scope.epoch != identity.target.epoch
        {
            return Err(ProviderError::Unauthorized);
        }
        let ready = self.ledger.authority_state(identity).await?.is_some_and(|state| {
            state.phase == AttemptPhase::Ready
                && state
                    .receipt
                    .as_ref()
                    .is_some_and(|receipt| receipt.sandbox_id.as_str() == lease.computer.as_str())
        });
        if ready { Ok(()) } else { Err(ProviderError::NotHeld) }
    }

    async fn await_state(&self, id: &ComputerId, expected: ComputerStatus) -> Result<Computer, ProviderError> {
        tokio::time::timeout(LIFECYCLE_TIMEOUT, async {
            loop {
                let computer = self.api.get(id).await?.ok_or(ProviderError::Lifecycle)?;
                if computer.status == expected {
                    return Ok(computer);
                }
                if computer.status.is_terminal() || computer.status == ComputerStatus::Deleting {
                    return Err(ProviderError::Lifecycle);
                }
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        })
        .await
        .map_err(|_| ProviderError::Deadline)?
    }

    async fn destroy(&self, identity: &LeaseAttemptIdentity, id: &ComputerId) -> Result<(), ProviderError> {
        let account = self.api.account_fingerprint().to_owned();
        let mut acknowledged = self
            .evidence
            .lock()
            .await
            .delete_was_accepted(identity, id.as_str(), &account);
        tokio::time::timeout(LIFECYCLE_TIMEOUT, async {
            loop {
                let state = match self.api.get(id).await? {
                    Some(computer) => computer.status,
                    None if acknowledged => return Ok(()),
                    None => return Err(ProviderError::UnconfirmedDeletion),
                };
                if state == ComputerStatus::Deleted {
                    return Ok(());
                }
                if state != ComputerStatus::Deleting {
                    match self.api.delete(id).await {
                        Ok(true) => {
                            self.evidence
                                .lock()
                                .await
                                .record_delete_accepted(identity, id.as_str(), &account)?;
                            acknowledged = true;
                        }
                        Ok(false) if acknowledged => {}
                        Ok(false) => return Err(ProviderError::UnconfirmedDeletion),
                        Err(ApiError::Http(StatusCode::CONFLICT)) => {}
                        Err(error) => return Err(error.into()),
                    }
                }
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        })
        .await
        .map_err(|_| ProviderError::Deadline)?
    }
}
