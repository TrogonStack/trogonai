use std::future::Future;
use std::time::Duration;

use tokio::time::{Instant, sleep, timeout, timeout_at};
use tracing::{info, warn};
use trogon_sandbox_contract::{LifecycleEvent, OutputStream, SandboxPhase};
use trogon_sandbox_protocol::{LifecycleEmitter, PhaseTimer, run_phase};

use crate::apply_state::ApplyState;
use crate::attempt::Attempt;
use crate::bounded_emitter::BoundedEmitter;
use crate::cancellable::cancellable;
use crate::output_lines::output_events;
use crate::prepared::Prepared;
use crate::provider_state::ProviderState;
use crate::run_token::run_token;
use crate::stuck_workload::StuckWorkload;
use crate::{
    GuestAdmission, InvokeError, MemoryCap, PublishedImage, RunExit, RunOutcome, SpecAdmission, WasmcloudLeaseError,
    WorkloadRenderInput, WorkloadState,
};

impl ProviderState {
    /// Runs one attempt to completion and emits its lifecycle: admit and publish the guest, apply
    /// the workload, invoke it once, then delete it and confirm it is gone.
    pub(crate) async fn run_attempt(&self, attempt: &Attempt) -> Result<(), WasmcloudLeaseError> {
        let emitter = BoundedEmitter(attempt.emitter.as_ref());
        emitter
            .emit(LifecycleEvent::Started {
                sandbox_id: attempt.sandbox_id.clone(),
            })
            .await;
        let mut applied = ApplyState::default();
        let mut published = false;
        let ran = self.stages(attempt, &emitter, &mut applied, &mut published).await;
        let reclaimed = if applied != ApplyState::NotSent {
            self.reclaim_phase(attempt, &emitter, applied).await
        } else {
            // The guest may have been published before the attempt stopped, by a cancel or a
            // timeout, and there is no workload whose reclaim would remove it.
            if published {
                self.retire_image(&attempt.name).await;
            }
            Ok(())
        };
        let mut outcome = match (ran, reclaimed) {
            (ran, Ok(())) => ran,
            (Ok(()), Err(cause)) => Err(WasmcloudLeaseError::Reclaim { cause, earlier: None }),
            (Err(earlier), Err(cause)) => Err(WasmcloudLeaseError::Reclaim {
                cause,
                earlier: Some(earlier.to_string()),
            }),
        };
        if outcome.is_ok() && attempt.cancel.is_cancelled() {
            outcome = Err(WasmcloudLeaseError::Cancelled);
        }
        emitter
            .emit(match &outcome {
                Ok(()) => LifecycleEvent::Completed {
                    sandbox_id: attempt.sandbox_id.clone(),
                },
                Err(WasmcloudLeaseError::Cancelled) => LifecycleEvent::Cancelled {
                    sandbox_id: attempt.sandbox_id.clone(),
                },
                Err(error) => LifecycleEvent::Failed {
                    sandbox_id: attempt.sandbox_id.clone(),
                    error: error.to_string(),
                },
            })
            .await;
        outcome
    }

    async fn stages(
        &self,
        attempt: &Attempt,
        emitter: &dyn LifecycleEmitter,
        applied: &mut ApplyState,
        published: &mut bool,
    ) -> Result<(), WasmcloudLeaseError> {
        let prepared = run_phase(Some(emitter), SandboxPhase::Allocate, None, || {
            before_deadline(attempt, self.prepare(attempt, published))
        })
        .await?;
        let token = run_token();
        let detail = Some(format!("image {}", prepared.image.digest()));
        let ingress_host = run_phase(Some(emitter), SandboxPhase::BootRuntime, detail, || {
            before_deadline(attempt, self.boot(attempt, &prepared, &token, applied))
        })
        .await?;
        let cpu_budget = Duration::from_secs(u64::from(prepared.spec.cpu_seconds().get()));
        self.execute(attempt, emitter, &ingress_host, &token, cpu_budget).await
    }

    async fn prepare(&self, attempt: &Attempt, published: &mut bool) -> Result<Prepared, WasmcloudLeaseError> {
        let spec = SpecAdmission::with_registries(&attempt.request.spec, &self.config.guest_registries)?;
        let fetched = self.ports.guests.fetch(spec.image()).await?;
        let composer = self.ports.composer.clone();
        let reservation = attempt.reservation.clone();
        let memory_mib = spec.memory_mib();
        let composed = tokio::task::spawn_blocking(move || {
            let _reservation = reservation;
            let guest = GuestAdmission::admit(fetched.bytes)?;
            let capped = MemoryCap::from_mib(memory_mib).apply(&guest)?;
            Ok::<_, WasmcloudLeaseError>(composer.compose(&capped)?)
        })
        .await
        .map_err(|_| WasmcloudLeaseError::TaskEnded)??;
        self.mark_image_pending(&attempt.name)
            .await
            .map_err(WasmcloudLeaseError::ImageJournal)?;
        *published = true;
        let image: PublishedImage = self
            .ports
            .publisher
            .publish(&self.config.publish.repository(&attempt.name), &composed)
            .await?;
        info!(
            workload = %attempt.name,
            guest_digest = %fetched.digest,
            composed_sha256 = %composed.sha256_hex(),
            image_digest = %image.digest(),
            "guest published"
        );
        Ok(Prepared { spec, image })
    }

    /// Applies the workload and waits until it runs. Returns the ingress host to invoke.
    async fn boot(
        &self,
        attempt: &Attempt,
        prepared: &Prepared,
        token: &str,
        applied: &mut ApplyState,
    ) -> Result<String, WasmcloudLeaseError> {
        let worker_id = self.ledger.worker_id().as_str();
        let input = WorkloadRenderInput {
            namespace: &self.config.namespace,
            worker_id,
            lease_id: attempt.lease_id.as_str(),
            attempt: &attempt.attempt_id,
            image: prepared.image.reference(),
            env: prepared.spec.env(),
            run_token: token,
            ingress_domain: &self.config.ingress_domain,
            allow_unsigned: self.config.allow_unsigned,
            memory_mib: prepared.spec.memory_mib(),
            allowed_hosts: &[],
        };
        let host = &self.ports.host;
        let namespace = &self.config.namespace;
        let deadline = attempt.deadline.min(Instant::now() + self.config.start_timeout);
        timeout_at(deadline, async {
            host.prepare_placement(namespace, &attempt.name).await?;
            match host.get(namespace, &attempt.name).await? {
                Some(existing) if !attempt.owner.owns(&existing) => {
                    return Err(WasmcloudLeaseError::ForeignWorkload(attempt.name.clone()));
                }
                _ => {}
            }
            *applied = ApplyState::Unconfirmed;
            if let Err(error) = host.apply(&input).await {
                match host.get(namespace, &attempt.name).await {
                    Ok(Some(entry)) if attempt.owner.owns(&entry) => {}
                    _ => return Err(WasmcloudLeaseError::Host(error)),
                }
            }
            *applied = ApplyState::Confirmed;
            self.wait_running(&attempt.name).await
        })
        .await
        .map_err(|_| WasmcloudLeaseError::StartTimeout(self.config.start_timeout))??;
        Ok(input.ingress_host())
    }

    async fn wait_running(&self, name: &str) -> Result<(), WasmcloudLeaseError> {
        loop {
            match self.ports.host.get(&self.config.namespace, name).await? {
                Some(entry) => match entry.status.state {
                    WorkloadState::Running => return Ok(()),
                    state @ (WorkloadState::Failed
                    | WorkloadState::Completed
                    | WorkloadState::Stopping
                    | WorkloadState::NotFound) => {
                        return Err(WasmcloudLeaseError::NotRunning { state: state.into() });
                    }
                    WorkloadState::Pending | WorkloadState::Other(_) => {}
                },
                None => {
                    return Err(WasmcloudLeaseError::NotRunning {
                        state: "absent".to_string(),
                    });
                }
            }
            sleep(self.config.poll_interval).await;
        }
    }

    async fn execute(
        &self,
        attempt: &Attempt,
        emitter: &dyn LifecycleEmitter,
        ingress_host: &str,
        token: &str,
        cpu_budget: Duration,
    ) -> Result<(), WasmcloudLeaseError> {
        let timer = PhaseTimer::start(SandboxPhase::Execute);
        emitter.emit(timer.phase_started()).await;
        let remaining = attempt.deadline.saturating_duration_since(Instant::now());
        let deadline = remaining.min(cpu_budget);
        if deadline.is_zero() {
            return Err(WasmcloudLeaseError::AttemptDeadline);
        }
        let host = self.ports.host.incarnation(&self.config.namespace, &attempt.name);
        let invoked = if attempt.cancel.is_cancelled() {
            Err(WasmcloudLeaseError::Cancelled)
        } else {
            let result = tokio::select! {
                biased;
                () = attempt.cancel.cancelled() => Err(WasmcloudLeaseError::Cancelled),
                run = timeout(deadline, self.ports.invoker.run(&self.config.ingress_url, ingress_host, token, deadline)) => {
                    match run {
                        Ok(result) => result.map_err(|error| invoke_failure(error, deadline)),
                        Err(_) => Err(WasmcloudLeaseError::TimedOut(deadline)),
                    }
                }
            };
            if matches!(
                result,
                Err(WasmcloudLeaseError::Cancelled
                    | WasmcloudLeaseError::TimedOut(_)
                    | WasmcloudLeaseError::Ambiguous(_))
            ) && let Some(host) = host
            {
                self.hold_runaway(&attempt.identity, host).await;
            }
            result
        };
        let result = match invoked {
            Ok(outcome) => self.settle_outcome(attempt, outcome).await,
            Err(error) => Err(error),
        };
        emitter
            .emit(match &result {
                Ok(()) => timer.complete(),
                Err(error) => timer.fail(error.to_string()),
            })
            .await;
        result
    }

    async fn settle_outcome(&self, attempt: &Attempt, outcome: RunOutcome) -> Result<(), WasmcloudLeaseError> {
        let delivery = async {
            for event in output_events(OutputStream::Stdout, &outcome.stdout, outcome.stdout_truncated)
                .into_iter()
                .chain(output_events(
                    OutputStream::Stderr,
                    &outcome.stderr,
                    outcome.stderr_truncated,
                ))
            {
                attempt.emitter.emit(event).await;
            }
        };
        if timeout(Duration::from_secs(2), delivery).await.is_err() {
            warn!(lease = %attempt.lease_id, "worker output evidence delivery timed out");
        }
        match outcome.exit {
            RunExit::Ok => Ok(()),
            RunExit::Err => Err(WasmcloudLeaseError::GuestFailed),
        }
    }

    async fn reclaim_phase(
        &self,
        attempt: &Attempt,
        emitter: &dyn LifecycleEmitter,
        applied: ApplyState,
    ) -> Result<(), crate::ReclaimError> {
        run_phase(Some(emitter), SandboxPhase::Reclaim, None, || async {
            self.reclaim_workload(
                &attempt.name,
                StuckWorkload {
                    identity: Some(attempt.identity.clone()),
                    owner: attempt.owner.clone(),
                    ambiguous_start: applied == ApplyState::Unconfirmed,
                },
            )
            .await
            .map(|_| ())
        })
        .await
    }
}

async fn before_deadline<T>(
    attempt: &Attempt,
    work: impl Future<Output = Result<T, WasmcloudLeaseError>>,
) -> Result<T, WasmcloudLeaseError> {
    cancellable(&attempt.cancel, async {
        if Instant::now() >= attempt.deadline {
            return Err(WasmcloudLeaseError::AttemptDeadline);
        }
        timeout_at(attempt.deadline, work)
            .await
            .map_err(|_| WasmcloudLeaseError::AttemptDeadline)?
    })
    .await
}

fn invoke_failure(error: InvokeError, deadline: Duration) -> WasmcloudLeaseError {
    match error {
        InvokeError::TimedOut => WasmcloudLeaseError::TimedOut(deadline),
        InvokeError::Ambiguous(_) | InvokeError::AmbiguousStatus(_) => WasmcloudLeaseError::Ambiguous(error),
        other => WasmcloudLeaseError::Invoke(other),
    }
}
