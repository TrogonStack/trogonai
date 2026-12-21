mod allocation;
mod creation;
pub(crate) mod native;
#[cfg(all(test, unix))]
mod tests;
mod validation;

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, RwLock};
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{
    CancelIntent, CommandOutput, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseId,
    ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderLease, RunCommandRequest,
    SandboxId, TenantId,
};
use trogon_sandbox_protocol::{AttemptLedger, AttemptLedgerError, AttemptPhase, CleanupState, VerbScope, subjects};

use self::allocation::Allocation;
use crate::provider_error::ProviderError;
use crate::vx::Vx;
use crate::{PROVIDER, VirtaxConfig};

struct HeldMachine {
    identity: LeaseAttemptIdentity,
    machine: String,
    user: Option<String>,
    working_dir: Option<String>,
}

pub(crate) struct Provider {
    pub(crate) api: Vx,
    pub(crate) transitions: crate::vx::transitions::Transitions,
    pub(crate) config: VirtaxConfig,
    pub(crate) ledger: Arc<AttemptLedger>,
    admission: Mutex<()>,
    provisioning: RwLock<()>,
    closed: CancellationToken,
}

/// Operator-only recovery while the worker is offline. The ledger lock excludes live assignments.
pub async fn confirm_absent(config: VirtaxConfig, key: String, attempt: DispatchAttemptId) -> anyhow::Result<()> {
    let api = Vx::new(config.vx_path.clone(), config.api.clone(), key)?;
    let provider = Provider::new(api, config)?;
    let state = provider
        .occupied()
        .await?
        .into_iter()
        .find(|state| state.identity.target.attempt_id == attempt)
        .ok_or_else(|| anyhow::anyhow!("no pending Virtax allocation for this attempt"))?;
    anyhow::ensure!(state.receipt.is_none(), "a confirmed machine requires normal cleanup");
    let disk = match provider.allocation(&state.identity)? {
        Allocation::CreatingDisk => None,
        Allocation::CreatingMachine { disk } => Some(disk),
        _ => anyhow::bail!("only an unconfirmed create can be reconciled"),
    };
    provider.api.verify_absence(attempt.as_str(), disk.as_deref()).await?;
    provider.record(&state.identity, Allocation::Absent)?;
    anyhow::ensure!(provider.purge(state.identity).await, "Virtax cleanup still pending");
    Ok(())
}

impl Provider {
    pub(crate) fn new(api: Vx, config: VirtaxConfig) -> anyhow::Result<Self> {
        config.validate()?;
        let ledger = AttemptLedger::open(
            config.state_dir.join("dispatch.sqlite"),
            PROVIDER,
            config.worker_id.clone(),
        )?;
        Ok(Self {
            api,
            config,
            transitions: Default::default(),
            ledger: Arc::new(ledger),
            admission: Mutex::new(()),
            provisioning: RwLock::new(()),
            closed: CancellationToken::new(),
        })
    }

    pub(crate) async fn close_placement(&self) {
        self.closed.cancel();
        let _drained = self.provisioning.write().await;
    }

    async fn occupied(&self) -> Result<Vec<CleanupState>, AttemptLedgerError> {
        Ok(self
            .ledger
            .try_states()
            .await?
            .into_iter()
            .filter(|state| state.allocation_started && !state.backend_cleaned)
            .collect())
    }

    pub(crate) async fn capacity_used(&self) -> Result<u32, AttemptLedgerError> {
        Ok(u32::try_from(self.occupied().await?.len()).unwrap_or(u32::MAX))
    }

    pub(crate) async fn holds(&self, lease: &LeaseId) -> Result<bool, AttemptLedgerError> {
        Ok(self
            .occupied()
            .await?
            .iter()
            .any(|state| &state.identity.lease_id == lease && state.phase == AttemptPhase::Ready))
    }

    pub(crate) async fn dispatch(&self, dispatch: ProviderDispatchPayload) -> Result<ProviderLease, ProviderError> {
        let plan = self.validate(&dispatch)?;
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
        let _provisioning = self.provisioning.read().await;
        if self.closed.is_cancelled() {
            return Err(ProviderError::PlacementClosed);
        }
        let mut started = false;
        let result = self
            .ledger
            .dispatch_with_deferred_start(&identity, &tenant, || async {
                started = true;
                self.provision(&identity, &plan).await
            })
            .await;
        if started && result.is_err() {
            self.purge(identity).await;
        }
        result
    }

    async fn provision(
        &self,
        identity: &LeaseAttemptIdentity,
        plan: &native::Provisioning,
    ) -> Result<ProviderLease, ProviderError> {
        {
            let _admission = self.admission.lock().await;
            let occupied = self.occupied().await?;
            if occupied
                .iter()
                .any(|state| state.identity.lease_id == identity.lease_id)
            {
                return Err(ProviderError::LeaseAlreadyActive);
            }
            if occupied.len() >= self.config.max_leases as usize {
                return Err(ProviderError::Capacity);
            }
            if self.closed.is_cancelled() {
                return Err(ProviderError::PlacementClosed);
            }
            self.record(identity, Allocation::CreatingDisk)?;
            self.ledger.start_allocation(identity).await?;
        }
        let attempt = identity.target.attempt_id.as_str();
        let disk = match self.api.create_disk(&self.config.image, attempt, plan).await {
            Ok(disk) => disk,
            Err(error) => {
                if error.definitely_refused_create() {
                    self.record(identity, Allocation::Absent)?;
                }
                return Err(error.into());
            }
        };
        if let Err(error) = self.record(identity, Allocation::Disk { disk: disk.clone() }) {
            self.api.remove_disk(&disk).await?;
            return Err(error);
        }
        tokio::select! {
            result = self.api.wait_disk(&disk) => result?,
            () = self.closed.cancelled() => return Err(ProviderError::PlacementClosed),
        }
        if self.closed.is_cancelled()
            || !self
                .ledger
                .authority_state(identity)
                .await?
                .is_some_and(|state| state.phase == AttemptPhase::Starting)
        {
            return Err(ProviderError::PlacementClosed);
        }
        self.record(identity, Allocation::CreatingMachine { disk: disk.clone() })?;
        let machine = match self.api.create_machine(&disk, attempt, plan).await {
            Ok(machine) => machine,
            Err(error) => {
                if error.definitely_refused_create() {
                    self.record(identity, Allocation::Disk { disk })?;
                }
                return Err(error.into());
            }
        };
        if let Err(error) = self.record(
            identity,
            Allocation::Machine {
                disk: disk.clone(),
                machine: machine.clone(),
                user: plan.user.clone(),
                working_dir: plan.working_dir.clone(),
            },
        ) {
            self.api.remove_machine(&machine).await?;
            self.api.remove_disk(&disk).await?;
            return Err(error);
        }
        let receipt = ProviderLease {
            sandbox_id: SandboxId::new(&machine)?,
            evidence_subject: subjects::evidence_subject(&identity.lease_id),
            worker_id: None,
            attempt_id: None,
            epoch: identity.target.epoch,
        };
        self.ledger.record_backend_receipt(identity, receipt.clone()).await?;
        tokio::select! {
            result = self.api.wait_machine(&machine) => result?,
            () = self.closed.cancelled() => return Err(ProviderError::PlacementClosed),
        }
        Ok(receipt)
    }

    pub(crate) async fn cleanup(
        &self,
        request: &ProviderCleanupRequest,
        tenant: Option<&TenantId>,
    ) -> ProviderCleanupResponse {
        let reply = self
            .ledger
            .cleanup(request, tenant, |state| async move {
                tokio::time::timeout(Duration::from_secs(90), self.destroy(state))
                    .await
                    .map_err(|_| ProviderError::Deadline)?
            })
            .await;
        if matches!(reply, ProviderCleanupResponse::Cleaned { .. }) {
            self.forget(&request.identity);
        }
        reply
    }

    async fn destroy(&self, state: CleanupState) -> Result<(), ProviderError> {
        if state.backend_cleaned {
            return Ok(());
        }
        let allocation = self.allocation(&state.identity)?;
        if let Some(receipt) = state.receipt
            && !matches!(&allocation, Allocation::Machine { machine, .. } if machine == receipt.sandbox_id.as_str())
        {
            return Err(ProviderError::AssignmentMismatch);
        }
        match allocation {
            Allocation::Absent => Ok(()),
            Allocation::CreatingDisk | Allocation::CreatingMachine { .. } => Err(ProviderError::UnconfirmedCreate),
            Allocation::Disk { disk } => Ok(self.api.remove_disk(&disk).await?),
            Allocation::Machine { disk, machine, .. } => {
                self.api.remove_machine(&machine).await?;
                self.transitions.forget(&machine).await;
                Ok(self.api.remove_disk(&disk).await?)
            }
        }
    }

    async fn purge(&self, identity: LeaseAttemptIdentity) -> bool {
        let request = ProviderCleanupRequest {
            identity,
            intent: CancelIntent::Purge,
        };
        if let ProviderCleanupResponse::Failed { message, .. } = self.cleanup(&request, None).await {
            tracing::warn!(%message, attempt = %request.identity.target.attempt_id, "Virtax cleanup remains pending");
            return false;
        }
        true
    }

    pub(crate) async fn drain(&self) -> Result<bool, AttemptLedgerError> {
        let mut clean = true;
        for state in self.occupied().await? {
            clean &= self.purge(state.identity).await;
        }
        Ok(clean)
    }

    async fn held(&self, lease: &LeaseId, scope: &VerbScope) -> Result<HeldMachine, ProviderError> {
        if &scope.lease_id != lease || scope.epoch.is_none() {
            return Err(ProviderError::Unauthorized);
        }
        let identity = LeaseAttemptIdentity {
            lease_id: scope.lease_id.clone(),
            provider: PROVIDER,
            target: DispatchTarget {
                worker_id: scope.worker_id.clone().ok_or(ProviderError::Unauthorized)?,
                attempt_id: scope.attempt_id.clone().ok_or(ProviderError::Unauthorized)?,
                epoch: scope.epoch,
            },
        };
        let state = self
            .ledger
            .authority_state(&identity)
            .await?
            .ok_or(ProviderError::Unauthorized)?;
        if state.tenant.as_ref() != Some(&scope.tenant) {
            return Err(ProviderError::Unauthorized);
        }
        let receipt = state
            .receipt
            .filter(|_| state.phase == AttemptPhase::Ready && !state.backend_cleaned)
            .ok_or(ProviderError::NotHeld)?;
        let Allocation::Machine {
            machine,
            user,
            working_dir,
            ..
        } = self.allocation(&identity)?
        else {
            return Err(ProviderError::AssignmentMismatch);
        };
        if machine != receipt.sandbox_id.as_str() {
            return Err(ProviderError::AssignmentMismatch);
        }
        crate::vx::checked_id(&machine, "mch_")?;
        Ok(HeldMachine {
            identity,
            machine,
            user,
            working_dir,
        })
    }

    pub(crate) async fn machine_for(&self, lease: &LeaseId, scope: &VerbScope) -> Result<String, ProviderError> {
        Ok(self.held(lease, scope).await?.machine)
    }

    pub(crate) async fn run(
        &self,
        request: &RunCommandRequest,
        scope: &VerbScope,
    ) -> Result<CommandOutput, ProviderError> {
        let HeldMachine {
            identity,
            machine,
            user,
            working_dir,
        } = self.held(&request.lease_id, scope).await?;
        validation::command(request)?;
        let output = self
            .api
            .exec_with_defaults(&machine, request, user.as_deref(), working_dir.as_deref())
            .await;
        // Disconnecting vx does not prove that the guest process stopped.
        if !matches!(&output, Ok(output) if !output.timed_out.is_timed_out()) {
            self.purge(identity).await;
        }
        Ok(output?)
    }
}
