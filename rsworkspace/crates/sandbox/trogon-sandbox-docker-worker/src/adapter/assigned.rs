use super::deferred_removal::Removal;
use super::{ActiveDockerLease, DockerWorkerProvider};
use anyhow::{Context, ensure};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use trogon_sandbox_contract::{
    LeaseAttemptIdentity, LeaseId, LifecycleEvent, ProviderCleanupRequest, ProviderCleanupResponse,
    ProviderDispatchPayload, ProviderKind, ProviderLease, SandboxId, TenantId,
};
use trogon_sandbox_protocol::AttemptLedger;
use trogon_sandbox_protocol::LifecycleEmitter;
use trogon_sandbox_protocol::global_verifier;
use trogon_sandbox_providers::BoundedDocker;
use trogon_sandbox_providers::is_missing_container;

impl DockerWorkerProvider {
    pub fn with_dispatch_ledger(mut self, ledger: Arc<AttemptLedger>) -> anyhow::Result<Self> {
        ensure!(
            ledger.worker_id().as_str() == self.worker_id,
            "Docker ledger and actual worker identity differ"
        );
        self.dispatch_ledger = Some(ledger);
        Ok(self)
    }

    pub fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        self.dispatch_ledger.as_ref()
    }

    pub fn mark_intake_ready(&self) {
        self.intake_ready.store(true, Ordering::Release);
        self.intake_notify.notify_waiters();
    }

    pub async fn wait_for_intake(&self) {
        loop {
            let notified = self.intake_notify.notified();
            if self.intake_ready.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }

    pub async fn targeted_intake_ready(&self) -> bool {
        if !self.intake_ready.load(Ordering::Acquire) || global_verifier().fresh_command_launch_fence().is_err() {
            return false;
        }
        match self.dispatch_ledger() {
            Some(ledger) => ledger.try_states().await.is_ok(),
            None => false,
        }
    }

    pub async fn require_legacy_intake(&self, lease: &LeaseId, assigned: bool) -> anyhow::Result<()> {
        if let Some(ledger) = self.dispatch_ledger() {
            ensure!(!assigned, "assigned Docker dispatch requires exact targeted intake");
            ensure!(
                ledger
                    .try_states()
                    .await?
                    .iter()
                    .all(|state| state.identity.lease_id != *lease),
                "Docker lease belongs to targeted intake, including its cleanup tombstone"
            );
        }
        Ok(())
    }

    fn validate_target_identity(&self, identity: &LeaseAttemptIdentity) -> anyhow::Result<()> {
        ensure!(
            identity.provider == ProviderKind::LocalDocker
                && identity.target.worker_id.as_str() == self.worker_id
                && identity.target.epoch.is_some_and(|epoch| epoch.get() > 0),
            "targeted Docker request must match its actual worker and nonzero epoch"
        );
        Ok(())
    }

    fn validate_target(&self, identity: &LeaseAttemptIdentity) -> anyhow::Result<()> {
        self.validate_target_identity(identity)?;
        global_verifier().fresh_command_launch_fence()?;
        Ok(())
    }

    async fn verify_targeted_native(&self, lease: &LeaseId, receipt: &ProviderLease) -> anyhow::Result<()> {
        ensure!(
            receipt.sandbox_id.as_str().len() == 64
                && receipt.sandbox_id.as_str().bytes().all(|byte| byte.is_ascii_hexdigit()),
            "targeted Docker receipt is not canonical"
        );
        let held = self
            .active
            .lock()
            .await
            .get(lease.as_str())
            .cloned()
            .context("targeted native registration missing")?;
        ensure!(
            held.container_id == receipt.sandbox_id.as_str()
                && held.dispatch_target_bound
                && held
                    .dispatch_target
                    .as_ref()
                    .is_some_and(|target| receipt.worker_id.as_ref() == Some(&target.worker_id)
                        && receipt.attempt_id.as_ref() == Some(&target.attempt_id)
                        && receipt.epoch == target.epoch),
            "targeted Docker receipt differs from its current assignment"
        );
        self.verify_held_native_birth(lease, &held).await
    }

    pub(super) async fn retain_allocated_assignment(
        &self,
        lease: &LeaseId,
        container_id: &str,
        assignment: Option<&LeaseAttemptIdentity>,
    ) -> anyhow::Result<ProviderLease> {
        let mut receipt = ProviderLease {
            sandbox_id: SandboxId::new(container_id)?,
            evidence_subject: trogon_sandbox_protocol::subjects::evidence_subject(lease),
            worker_id: None,
            attempt_id: None,
            epoch: None,
        };
        if let Some(identity) = assignment {
            self.validate_target_identity(identity)?;
            ensure!(identity.lease_id == *lease, "allocation receipt changed lease identity");
            {
                let mut active = self.active.lock().await;
                let held = active
                    .get_mut(lease.as_str())
                    .context("allocated Docker lease has no registration")?;
                ensure!(held.container_id == container_id, "allocated native receipt changed");
                held.dispatch_target = Some(identity.target.clone());
                held.dispatch_target_bound = true;
                held.warm_pool_eligible = false;
            }
            receipt.worker_id = Some(identity.target.worker_id.clone());
            receipt.attempt_id = Some(identity.target.attempt_id.clone());
            receipt.epoch = identity.target.epoch;
            self.dispatch_ledger()
                .context("targeted receipt ledger unavailable")?
                .record_backend_receipt(identity, receipt.clone())
                .await?;
        }
        Ok(receipt)
    }

    pub async fn dispatch_targeted(&self, payload: &ProviderDispatchPayload) -> anyhow::Result<ProviderLease> {
        let target = payload
            .target
            .clone()
            .context("targeted Docker dispatch requires an assignment")?;
        let identity = LeaseAttemptIdentity {
            lease_id: payload.lease_id.clone(),
            provider: ProviderKind::LocalDocker,
            target,
        };
        self.validate_target(&identity)?;
        let ledger = self
            .dispatch_ledger()
            .context("Docker targeted intake is unavailable")?;
        let receipt = ledger
            .dispatch(&identity, &payload.request.tenant, || async {
                let _gate = self.authority_gate(&payload.lease_id).lock_owned().await;
                ensure!(
                    !self.active.lock().await.contains_key(payload.lease_id.as_str()),
                    "Docker lease is already held"
                );
                let _slot = self.reserve_lease_slot(&payload.lease_id).await?;
                let lifecycle = crate::nats_lifecycle::NatsLifecycleEmitter::new(
                    self.js.clone(),
                    trogon_sandbox_protocol::lifecycle_subject(&payload.lease_id),
                );
                lifecycle
                    .emit(LifecycleEvent::Started {
                        sandbox_id: SandboxId::new(payload.lease_id.as_str())?,
                    })
                    .await;
                let provision =
                    trogon_sandbox_protocol::PhaseTimer::start(trogon_sandbox_contract::SandboxPhase::Allocate);
                lifecycle.emit(provision.phase_started()).await;
                let receipt = match self
                    .lease_locked_with_assignment(&payload.request, &payload.lease_id, Some(&identity))
                    .await
                {
                    Ok(receipt) => receipt,
                    Err(error) => {
                        lifecycle.emit(provision.fail(error.to_string())).await;
                        lifecycle
                            .emit(LifecycleEvent::Failed {
                                sandbox_id: SandboxId::new(payload.lease_id.as_str())?,
                                error: error.to_string(),
                            })
                            .await;
                        return Err(error);
                    }
                };
                self.verify_targeted_native(&payload.lease_id, &receipt).await?;
                lifecycle.emit(provision.complete()).await;
                Ok(receipt)
            })
            .await?;
        let _gate = self.authority_gate(&payload.lease_id).lock_owned().await;
        ensure!(
            self.active
                .lock()
                .await
                .get(payload.lease_id.as_str())
                .is_some_and(|held| held.container_id == receipt.sandbox_id.as_str()
                    && held.dispatch_target_bound
                    && held.dispatch_target.as_ref() == Some(&identity.target)
                    && *held.request == payload.request),
            "targeted Docker replay lost its exact held registration"
        );
        ensure!(
            receipt.worker_id.as_ref() == Some(&identity.target.worker_id)
                && receipt.attempt_id.as_ref() == Some(&identity.target.attempt_id)
                && receipt.epoch == identity.target.epoch,
            "targeted Docker receipt lost its signed assignment"
        );
        self.verify_targeted_native(&payload.lease_id, &receipt).await?;
        crate::nats_lifecycle::NatsLifecycleEmitter::new(
            self.js.clone(),
            trogon_sandbox_protocol::lifecycle_subject(&payload.lease_id),
        )
        .emit(LifecycleEvent::Completed {
            sandbox_id: receipt.sandbox_id.clone(),
        })
        .await;
        Ok(receipt)
    }

    pub async fn cleanup_targeted(
        self: &Arc<Self>,
        request: &ProviderCleanupRequest,
        tenant: &TenantId,
    ) -> ProviderCleanupResponse {
        let failed = |error: anyhow::Error| ProviderCleanupResponse::Failed {
            identity: request.identity.clone(),
            message: format!("{error:#}"),
        };
        if let Err(error) = self.validate_target_identity(&request.identity) {
            return failed(error);
        }
        let Some(ledger) = self.dispatch_ledger() else {
            return failed(anyhow::anyhow!("Docker targeted cleanup is unavailable"));
        };
        super::disposal_deadline::within_cleanup_budget(async {
            let deadline = super::disposal_deadline::cleanup_deadline();
            ledger
                .cleanup_until(deadline, request, Some(tenant), |state| async move {
                    let _gate =
                        acquire_cleanup_authority_gate(self.authority_gate(&state.identity.lease_id), deadline).await?;
                    let Some(receipt) = state.receipt else {
                        return self.cleanup_unreceipted(&state.identity, tenant, _gate).await;
                    };
                    ensure!(
                        receipt.worker_id.as_ref() == Some(&state.identity.target.worker_id)
                            && receipt.attempt_id.as_ref() == Some(&state.identity.target.attempt_id)
                            && receipt.epoch == state.identity.target.epoch,
                        "Docker cleanup receipt changed its exact assignment"
                    );
                    // Answer once the container and its sidecar have stopped; removal finishes in the background. The
                    // teardown confirms both before it releases the lease, so its answer stands without another inspection.
                    let held = self
                        .teardown_held_locked(&state.identity.lease_id, Removal::Defer, |held| {
                            ensure!(
                                held.request.tenant == *tenant
                                    && held.container_id == receipt.sandbox_id.as_str()
                                    && held.bound_target() == Some(&state.identity.target),
                                "Docker cleanup differs from its held tenant, assignment or native receipt"
                            );
                            Ok(true)
                        })
                        .await?;
                    if !held {
                        // An earlier attempt may have released the lease after its
                        // container stopped, with Docker still removing it.
                        let stopped = match self
                            .docker
                            .bounded_inspect_container(receipt.sandbox_id.as_str(), None)
                            .await
                        {
                            Err(error) if is_missing_container(&error, receipt.sandbox_id.as_str()) => true,
                            Ok(inspected) => super::deferred_removal::stopped(receipt.sandbox_id.as_str(), &inspected)?,
                            Err(error) => {
                                return Err(anyhow::Error::new(error).context("unheld Docker cleanup inspection"));
                            }
                        };
                        ensure!(stopped, "unheld Docker cleanup found its container still running");
                    }
                    Ok(())
                })
                .await
        })
        .await
    }

    /// Tears down the lease's held registration for a cleanup, with the lease's authority gate held, when `claim`
    /// accepts it; `claim` refuses a registration the cleanup must not leave by returning an error. The registration
    /// never returns to the warm pool: its terminals close, it is cancelled, and, by `removal`, its container and sidecar
    /// are confirmed gone or only stopped. Returns whether a registration was torn down.
    pub(super) async fn teardown_held_locked(
        &self,
        lease: &LeaseId,
        removal: Removal,
        claim: impl FnOnce(&ActiveDockerLease) -> anyhow::Result<bool>,
    ) -> anyhow::Result<bool> {
        let (container, sidecar) = {
            let mut active = self.active.lock().await;
            let Some(held) = active.get_mut(lease.as_str()) else {
                return Ok(false);
            };
            if !claim(held)? {
                return Ok(false);
            }
            held.warm_pool_eligible = false;
            (held.container_id.clone(), held.sidecar_id.clone())
        };
        self.terminals.close_lease(&self.js.client(), lease).await;
        self.cancel_locked_with(lease, removal).await?;
        // A deferred teardown has already waited for the sidecar to stop, and
        // Docker is removing it.
        if removal == Removal::Confirm {
            if let Some(sidecar) = sidecar {
                self.inner.engine().remove(&sidecar).await?;
                self.confirm_container_absence(&sidecar).await?;
            }
            self.confirm_container_absence(&container).await?;
        }
        Ok(true)
    }
}

fn authority_gate_timeout_message(started: tokio::time::Instant, deadline: tokio::time::Instant) -> &'static str {
    let mut message = "waiting for the lease authority gate exceeded the cleanup budget";
    if started >= deadline {
        message = "the cleanup budget was already spent before the lease authority gate wait";
    }
    message
}

async fn acquire_cleanup_authority_gate(
    gate: Arc<tokio::sync::Mutex<()>>,
    deadline: tokio::time::Instant,
) -> anyhow::Result<tokio::sync::OwnedMutexGuard<()>> {
    let started = tokio::time::Instant::now();
    tokio::time::timeout_at(deadline, gate.lock_owned())
        .await
        .map_err(|_| anyhow::anyhow!(authority_gate_timeout_message(started, deadline)))
}

#[cfg(test)]
mod tests;
