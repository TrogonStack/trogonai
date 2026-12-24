use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;
use trogon_sandbox_contract::{
    ExecutionId, KillCommandResponse, LeaseError, LeaseId, OutputRetention, RestartCommandResponse, StdinChunk,
    StdinEof, StdinMode, StdinSeq, StopCommandResponse, StopSignal, UnixSignal, WriteStdinResponse,
};

use trogon_sandbox_providers::{K8sMicroVmProvider, MarkerSignalOutcome, ProcessIdentity};

use crate::active_k8s_lease::ActiveK8sLease;
use crate::completion::{bound_completion, execution_marker};
use crate::constants::{MARKER_POLL_INTERVAL, MARKER_WAIT, STOP_KILL_SETTLE, STOP_POLL_INTERVAL};
use crate::execution_status::ExecutionStatus;
use crate::execution_tracker::AttachedExec;
use crate::k8s_worker_provider::TrackedFamily;
use crate::signal_outcome::SignalOutcome;
use crate::stop_outcome::StopOutcome;
use crate::stored_launch::StoredLaunch;
use crate::{CommandBuilder, K8sWorkerError, K8sWorkerProvider, PollOutcome};

/// Reconciles `execution_id`'s tracked family with one scan: the identities
/// `checked` were looked for and are replaced by `survivors`; identities
/// another request recorded meanwhile are kept. A call from another lease,
/// or after the lease ended, never mutates the family. Returns the family
/// that results, so a decision can rest on current evidence rather than on
/// this scan's snapshot alone.
async fn reconcile_tracked_family(
    tracked_families: &Mutex<HashMap<String, TrackedFamily>>,
    active: &Mutex<HashMap<LeaseId, ActiveK8sLease>>,
    lease_id: &LeaseId,
    execution_id: &str,
    checked: &[ProcessIdentity],
    survivors: Vec<ProcessIdentity>,
) -> Vec<ProcessIdentity> {
    let mut tracked = tracked_families.lock().await;
    if tracked
        .get(execution_id)
        .is_some_and(|family| family.lease_id != *lease_id)
    {
        return Vec::new();
    }
    if !active.lock().await.contains_key(lease_id) {
        // The lease is gone: a late scan must not recreate its state.
        tracked.remove(execution_id);
        return Vec::new();
    }
    let mut current: Vec<ProcessIdentity> = tracked
        .get(execution_id)
        .map(|family| {
            family
                .members
                .iter()
                .copied()
                .filter(|member| !checked.contains(member))
                .collect()
        })
        .unwrap_or_default();
    for survivor in survivors {
        if !current.contains(&survivor) {
            current.push(survivor);
        }
    }
    if current.is_empty() {
        tracked.remove(execution_id);
    } else {
        tracked.insert(
            execution_id.to_string(),
            TrackedFamily {
                lease_id: lease_id.clone(),
                members: current.clone(),
            },
        );
    }
    current
}

/// Kills the process tree of the execution tagged `marker`, so a command that
/// outlived its timeout does not linger. The scan starts from the survivors
/// an earlier control request tracked, and the recorded family is reconciled
/// with what it found: a kill that leaves anything tracked is unconfirmed.
async fn kill_by_marker(
    inner: Arc<K8sMicroVmProvider>,
    sandbox_id: String,
    marker: String,
    tracked_families: Arc<Mutex<HashMap<String, TrackedFamily>>>,
    active: Arc<Mutex<HashMap<LeaseId, ActiveK8sLease>>>,
    lease_id: LeaseId,
    execution_id: String,
) -> Result<(), K8sWorkerError> {
    let checked = {
        let tracked = tracked_families.lock().await;
        tracked
            .get(&execution_id)
            .filter(|family| family.lease_id == lease_id)
            .map(|family| family.members.clone())
            .unwrap_or_default()
    };
    let outcome = inner
        .signal_exec_by_marker_tracked(&sandbox_id, &marker, UnixSignal::Kill, &checked)
        .await;
    let survivors = match &outcome {
        MarkerSignalOutcome::Confirmed(alive) => alive.clone(),
        // An unconfirmed scan that named nothing cannot vouch that the
        // tracked survivors are gone.
        MarkerSignalOutcome::Survivors(alive) if alive.is_empty() => checked.clone(),
        MarkerSignalOutcome::Survivors(alive) => alive.clone(),
        MarkerSignalOutcome::Failed => checked.clone(),
        MarkerSignalOutcome::NoMatch => Vec::new(),
    };
    let current = reconcile_tracked_family(
        &tracked_families,
        &active,
        &lease_id,
        &execution_id,
        &checked,
        survivors,
    )
    .await;
    match outcome {
        MarkerSignalOutcome::Confirmed(_) if current.is_empty() => Ok(()),
        MarkerSignalOutcome::NoMatch
        | MarkerSignalOutcome::Confirmed(_)
        | MarkerSignalOutcome::Survivors(_)
        | MarkerSignalOutcome::Failed => Err(K8sWorkerError::TerminationUnconfirmed),
    }
}

impl K8sWorkerProvider {
    /// Starts `command` inside `lease_id`'s running pod without waiting for it
    /// to finish: spawns a background task that runs the (blocking, from the
    /// k8s exec API's perspective) exec to completion and records its result,
    /// returning a generated `execution_id` immediately so the caller can poll
    /// via [`Self::poll_command_execution`]. Returns `None` if `lease_id` has
    /// no active lease on this worker, matching [`Self::exec_in_pod_for_lease`].
    ///
    /// The command is bounded by `timeout` (a command that outlives it is
    /// killed in the pod and polls as `timed_out`) and each retained stream by
    /// `max_output_bytes`. `build` receives the execution id and must put
    /// [`CommandEnv::RESERVED_KEY`](trogon_sandbox_contract::CommandEnv::RESERVED_KEY) in the command's environment,
    /// which is what [`Self::kill_command_for_lease`] and the timeout use to
    /// find the process tree.
    pub async fn start_detached_exec_for_lease(
        &self,
        lease_id: &LeaseId,
        build: CommandBuilder,
        stdin: StdinMode,
        retention: OutputRetention,
        timeout: Duration,
        max_output_bytes: usize,
    ) -> Option<String> {
        self.sandbox_for_lease(lease_id).await?;
        let launch = StoredLaunch {
            lease_id: lease_id.clone(),
            build,
            stdin,
            retention,
            timeout,
            max_output_bytes,
        };
        let execution_id = self.spawn_launch(&launch).await?;
        self.launches.lock().await.insert(execution_id.clone(), launch);
        Some(execution_id)
    }

    /// Runs `launch` under a fresh execution id. `None` when its lease is no
    /// longer active on this worker.
    async fn spawn_launch(&self, launch: &StoredLaunch) -> Option<String> {
        let lease_id = launch.lease_id.clone();
        let sandbox_id = self.sandbox_for_lease(&lease_id).await?;
        let inner = Arc::clone(&self.inner);
        let execution_id = uuid::Uuid::now_v7().to_string();
        let command = (launch.build)(&execution_id);
        let marker = execution_marker(&execution_id);
        let StoredLaunch {
            stdin,
            retention,
            timeout,
            max_output_bytes,
            ..
        } = launch.clone();
        let retained = Some((self.executions.clone(), execution_id.clone()));
        let kill_families = Arc::clone(&self.tracked_families);
        let kill_active = Arc::clone(&self.active);
        let kill_lease = lease_id.clone();
        let kill_execution = execution_id.clone();
        if stdin == StdinMode::Closed && retention == OutputRetention::Buffer {
            return Some(
                self.executions
                    .spawn(lease_id, execution_id, move || async move {
                        let executing = inner.clone();
                        let pod = sandbox_id.clone();
                        let completion = Box::pin(async move {
                            Ok(executing.exec_in_pod_capped(&pod, command, max_output_bytes).await?)
                        });
                        bound_completion(
                            completion,
                            timeout,
                            move || {
                                kill_by_marker(
                                    inner,
                                    sandbox_id,
                                    marker,
                                    kill_families,
                                    kill_active,
                                    kill_lease,
                                    kill_execution,
                                )
                            },
                            retained,
                        )
                        .await
                    })
                    .await,
            );
        }
        Some(
            self.executions
                .spawn_attached(lease_id, execution_id, stdin, move || async move {
                    let exec = inner
                        .exec_in_pod_interactive(&sandbox_id, command, retention, max_output_bytes)
                        .await?;
                    let completion: crate::execution_tracker::Completion =
                        Box::pin(async move { Ok(exec.completion.await?) });
                    let completion = bound_completion(
                        completion,
                        timeout,
                        move || {
                            kill_by_marker(
                                inner,
                                sandbox_id,
                                marker,
                                kill_families,
                                kill_active,
                                kill_lease,
                                kill_execution,
                            )
                        },
                        retained,
                    );
                    Ok(AttachedExec {
                        stdin: exec.stdin,
                        completion,
                    })
                })
                .await,
        )
    }

    /// The live family an earlier scan of `execution_id` recorded, if the
    /// execution still belongs to `lease_id`.
    async fn tracked_family(&self, lease_id: &LeaseId, execution_id: &str) -> Vec<ProcessIdentity> {
        self.tracked_families
            .lock()
            .await
            .get(execution_id)
            .filter(|family| family.lease_id == *lease_id)
            .map(|family| family.members.clone())
            .unwrap_or_default()
    }

    /// Records the live family `execution_id`'s last scan saw through
    /// [`reconcile_tracked_family`], which preserves identities recorded
    /// concurrently and never mutates another lease's family.
    async fn reconcile_tracked_family(
        &self,
        lease_id: &LeaseId,
        execution_id: &str,
        checked: &[ProcessIdentity],
        survivors: Vec<ProcessIdentity>,
    ) -> Vec<ProcessIdentity> {
        reconcile_tracked_family(
            &self.tracked_families,
            &self.active,
            lease_id,
            execution_id,
            checked,
            survivors,
        )
        .await
    }

    /// Signals the process tree of a detached command. Returns `None` if
    /// `lease_id` has no active lease on this worker, matching
    /// [`Self::exec_in_pod_for_lease`]. A finished command answers
    /// `AlreadyCompleted`; an unknown one, or one owned by another lease,
    /// `NotFound`.
    pub async fn kill_command_for_lease(
        &self,
        lease_id: &LeaseId,
        execution_id: &str,
        signal: UnixSignal,
    ) -> Option<KillCommandResponse> {
        let checked = self.tracked_family(lease_id, execution_id).await;
        let mut tracked = checked.clone();
        let outcome = self
            .signal_command(lease_id, execution_id, signal, &mut tracked)
            .await?;
        let current = self
            .reconcile_tracked_family(lease_id, execution_id, &checked, tracked)
            .await;
        Some(match outcome {
            // A SIGKILL that leaves anything tracked unchecked is unconfirmed;
            // a softer signal reports delivery and keeps the survivors tracked.
            SignalOutcome::Signaled if signal != UnixSignal::Kill || current.is_empty() => {
                KillCommandResponse::Signaled
            }
            SignalOutcome::Signaled => KillCommandResponse::Denied(LeaseError::Backend {
                message: "termination is unconfirmed".into(),
            }),
            // A concurrent request recorded survivors this call never
            // checked: completion stays unconfirmed.
            SignalOutcome::AlreadyCompleted if current.is_empty() => KillCommandResponse::AlreadyCompleted,
            SignalOutcome::AlreadyCompleted | SignalOutcome::Unconfirmed => {
                KillCommandResponse::Denied(LeaseError::Backend {
                    message: "termination is unconfirmed".into(),
                })
            }
            SignalOutcome::NotFound => KillCommandResponse::NotFound,
        })
    }

    async fn signal_command(
        &self,
        lease_id: &LeaseId,
        execution_id: &str,
        signal: UnixSignal,
        tracked: &mut Vec<ProcessIdentity>,
    ) -> Option<SignalOutcome> {
        let sandbox_id = self.sandbox_for_lease(lease_id).await?;
        let marker = execution_marker(execution_id);
        match self.executions.status(lease_id, execution_id).await {
            ExecutionStatus::Unknown => return Some(SignalOutcome::NotFound),
            ExecutionStatus::Finished => {
                if tracked.is_empty() {
                    return Some(SignalOutcome::AlreadyCompleted);
                }
                // The exec ended, but an earlier scan left survivors tracked:
                // signal them rather than claiming nothing is left.
                return Some(
                    match self
                        .inner
                        .signal_exec_by_marker_tracked(&sandbox_id, &marker, signal, tracked)
                        .await
                    {
                        MarkerSignalOutcome::Confirmed(alive) => {
                            *tracked = alive;
                            SignalOutcome::Signaled
                        }
                        MarkerSignalOutcome::Survivors(alive) => {
                            // An unconfirmed scan that named nothing cannot
                            // vouch that the tracked survivors are gone.
                            if !alive.is_empty() {
                                *tracked = alive;
                            }
                            SignalOutcome::Unconfirmed
                        }
                        MarkerSignalOutcome::NoMatch => {
                            *tracked = Vec::new();
                            SignalOutcome::AlreadyCompleted
                        }
                        MarkerSignalOutcome::Failed => SignalOutcome::Unconfirmed,
                    },
                );
            }
            ExecutionStatus::Running => {}
        }
        // The process may not have started yet: the marker only shows once
        // the exec is running in the pod, so give it a moment.
        let deadline = tokio::time::Instant::now() + MARKER_WAIT;
        loop {
            match self
                .inner
                .signal_exec_by_marker_tracked(&sandbox_id, &marker, signal, tracked)
                .await
            {
                MarkerSignalOutcome::Confirmed(alive) => {
                    *tracked = alive;
                    return Some(SignalOutcome::Signaled);
                }
                MarkerSignalOutcome::Survivors(alive) => {
                    // An unconfirmed scan that named nothing cannot vouch
                    // that the tracked survivors are gone.
                    if !alive.is_empty() {
                        *tracked = alive;
                    }
                    return Some(SignalOutcome::Unconfirmed);
                }
                MarkerSignalOutcome::NoMatch => *tracked = Vec::new(),
                MarkerSignalOutcome::Failed => {
                    // A failed scan cannot confirm tracked survivors gone.
                    if !tracked.is_empty() {
                        return Some(SignalOutcome::Unconfirmed);
                    }
                }
            }
            match self.executions.status(lease_id, execution_id).await {
                ExecutionStatus::Finished => return Some(SignalOutcome::AlreadyCompleted),
                ExecutionStatus::Unknown => return Some(SignalOutcome::NotFound),
                ExecutionStatus::Running => {}
            }
            if tokio::time::Instant::now() >= deadline {
                return Some(SignalOutcome::NotFound);
            }
            tokio::time::sleep(MARKER_POLL_INTERVAL).await;
        }
    }

    /// Waits up to `limit` for `execution_id` to stop running.
    async fn wait_finished(&self, lease_id: &LeaseId, execution_id: &str, limit: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            if self.executions.status(lease_id, execution_id).await != ExecutionStatus::Running {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(STOP_POLL_INTERVAL).await;
        }
    }

    /// Ends a detached command gracefully: SIGTERM, then SIGKILL when it is
    /// still running after `grace`. The reply names the signal that ended it.
    /// Returns `None` if `lease_id` has no active lease on this worker. A
    /// finished command answers `AlreadyCompleted`; an unknown one, or one
    /// owned by another lease, `NotFound`.
    pub async fn stop_command_for_lease(
        &self,
        lease_id: &LeaseId,
        execution_id: &str,
        grace: Duration,
    ) -> Option<StopCommandResponse> {
        Some(match self.stop_command(lease_id, execution_id, grace).await? {
            StopOutcome::Stopped(signal) => StopCommandResponse::Stopped { signal },
            StopOutcome::AlreadyCompleted => StopCommandResponse::AlreadyCompleted,
            StopOutcome::NotFound => StopCommandResponse::NotFound,
            StopOutcome::StillRunning => StopCommandResponse::Denied(LeaseError::Backend {
                message: "command still running after SIGKILL".to_string(),
            }),
        })
    }

    async fn stop_command(&self, lease_id: &LeaseId, execution_id: &str, grace: Duration) -> Option<StopOutcome> {
        let sandbox_id = self.sandbox_for_lease(lease_id).await?;
        let marker = execution_marker(execution_id);
        let checked = self.tracked_family(lease_id, execution_id).await;
        let mut tracked = checked.clone();
        let mut skip_grace = false;
        let mut term_delivered = false;
        let term = self
            .signal_command(lease_id, execution_id, UnixSignal::Term, &mut tracked)
            .await?;
        let mut current = self
            .reconcile_tracked_family(lease_id, execution_id, &checked, tracked)
            .await;
        tracked = current.clone();
        match term {
            SignalOutcome::NotFound => return Some(StopOutcome::NotFound),
            SignalOutcome::AlreadyCompleted => {
                // The exec ended, but a descendant can outlive it. An empty
                // family confirms the stop; a live one is SIGKILLed rather
                // than merely denied. No TERM scan ran, so a family that
                // vanishes before the kill is simply already completed.
                match self.inner.probe_marker_family(&sandbox_id, &marker, &tracked).await {
                    Some(alive) if alive.is_empty() => {
                        current = self
                            .reconcile_tracked_family(lease_id, execution_id, &tracked, Vec::new())
                            .await;
                        tracked = current.clone();
                        if current.is_empty() {
                            return Some(StopOutcome::AlreadyCompleted);
                        }
                        skip_grace = true;
                    }
                    Some(alive) => {
                        current = self
                            .reconcile_tracked_family(lease_id, execution_id, &tracked, alive)
                            .await;
                        tracked = current.clone();
                        skip_grace = true;
                    }
                    None => return Some(StopOutcome::StillRunning),
                }
            }
            // A TERM scan that leaves survivors is not a confirmed stop: the
            // grace period and the SIGKILL scan decide, with the survivors tracked.
            SignalOutcome::Signaled | SignalOutcome::Unconfirmed => term_delivered = true,
        }
        if !skip_grace {
            // The exec and its family get the whole grace period: the exec can
            // end while a descendant is still shutting down.
            let deadline = tokio::time::Instant::now() + grace;
            let mut pause = STOP_POLL_INTERVAL;
            loop {
                if self.executions.status(lease_id, execution_id).await != ExecutionStatus::Running {
                    match self.inner.probe_marker_family(&sandbox_id, &marker, &tracked).await {
                        Some(alive) if alive.is_empty() => {
                            current = self
                                .reconcile_tracked_family(lease_id, execution_id, &tracked, Vec::new())
                                .await;
                            tracked = current.clone();
                            if current.is_empty() {
                                return Some(StopOutcome::Stopped(StopSignal::Term));
                            }
                        }
                        Some(alive) => {
                            current = self
                                .reconcile_tracked_family(lease_id, execution_id, &tracked, alive)
                                .await;
                            tracked = current.clone();
                        }
                        None => {}
                    }
                }
                if tokio::time::Instant::now() >= deadline {
                    break;
                }
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(Duration::from_secs(1));
            }
        }
        // Escalate to SIGKILL for the whole marker family, whether or not
        // the original exec already finished: a descendant can outlive it.
        // Read the stored family first: a concurrent request may have
        // recorded more survivors while this stop waited out its grace.
        let checked = self.tracked_family(lease_id, execution_id).await;
        let outcome = match self
            .inner
            .signal_exec_by_marker_tracked(&sandbox_id, &marker, UnixSignal::Kill, &checked)
            .await
        {
            MarkerSignalOutcome::Confirmed(alive) => {
                tracked = alive;
                SignalOutcome::Signaled
            }
            MarkerSignalOutcome::NoMatch => {
                tracked = Vec::new();
                SignalOutcome::AlreadyCompleted
            }
            MarkerSignalOutcome::Survivors(alive) => {
                // An unconfirmed scan that named nothing cannot vouch that
                // the tracked survivors are gone.
                tracked = if alive.is_empty() { checked.clone() } else { alive };
                SignalOutcome::Unconfirmed
            }
            MarkerSignalOutcome::Failed => {
                tracked = checked.clone();
                SignalOutcome::Unconfirmed
            }
        };
        current = self
            .reconcile_tracked_family(lease_id, execution_id, &checked, tracked)
            .await;
        let killed =
            if !current.is_empty() && matches!(outcome, SignalOutcome::Signaled | SignalOutcome::AlreadyCompleted) {
                // A concurrent request recorded survivors this scan never checked.
                SignalOutcome::Unconfirmed
            } else {
                outcome
            };
        match killed {
            SignalOutcome::Signaled => {}
            // Nothing matched the kill scan: the family is gone, and the stop
            // counts as ended by the grace-period SIGTERM once the exec
            // itself has settled too.
            SignalOutcome::AlreadyCompleted => {
                return Some(if self.wait_finished(lease_id, execution_id, STOP_KILL_SETTLE).await {
                    // The family ended between the signals. When a TERM scan
                    // ran, the stop counts as ended by the grace-period
                    // SIGTERM; when the exec had already finished and no TERM
                    // was delivered, it is simply already completed.
                    if term_delivered {
                        StopOutcome::Stopped(StopSignal::Term)
                    } else {
                        StopOutcome::AlreadyCompleted
                    }
                } else {
                    StopOutcome::StillRunning
                });
            }
            SignalOutcome::NotFound => return Some(StopOutcome::NotFound),
            SignalOutcome::Unconfirmed => return Some(StopOutcome::StillRunning),
        }
        Some(if self.wait_finished(lease_id, execution_id, STOP_KILL_SETTLE).await {
            StopOutcome::Stopped(StopSignal::Kill)
        } else {
            StopOutcome::StillRunning
        })
    }

    /// Runs a detached command again from the request it started with, under
    /// a new execution id. A command still running is stopped first with
    /// `grace`. Returns `None` if `lease_id` has no active lease on this
    /// worker.
    pub async fn restart_command_for_lease(
        &self,
        lease_id: &LeaseId,
        execution_id: &str,
        grace: Duration,
    ) -> Option<RestartCommandResponse> {
        self.sandbox_for_lease(lease_id).await?;
        let launch = match self.launches.lock().await.get(execution_id) {
            Some(l) if &l.lease_id == lease_id => l.clone(),
            _ => return Some(RestartCommandResponse::NotFound),
        };
        match self.stop_command(lease_id, execution_id, grace).await? {
            StopOutcome::Stopped(_) | StopOutcome::AlreadyCompleted => {}
            StopOutcome::NotFound => return Some(RestartCommandResponse::NotFound),
            StopOutcome::StillRunning => {
                return Some(RestartCommandResponse::Denied(LeaseError::Backend {
                    message: "command still running after SIGKILL".to_string(),
                }));
            }
        }
        let new_id = self.spawn_launch(&launch).await?;
        self.launches.lock().await.insert(new_id.clone(), launch);
        Some(RestartCommandResponse::Restarted {
            execution_id: ExecutionId::new(new_id),
        })
    }

    /// Delivers one stdin write to an interactive detached command. Returns
    /// `None` if `lease_id` has no active lease on this worker, matching
    /// [`Self::exec_in_pod_for_lease`].
    pub async fn write_stdin_for_lease(
        &self,
        lease_id: &LeaseId,
        execution_id: &str,
        seq: StdinSeq,
        data: StdinChunk,
        eof: StdinEof,
    ) -> Option<WriteStdinResponse> {
        self.sandbox_for_lease(lease_id).await?;
        Some(
            self.executions
                .write_stdin(lease_id, execution_id, seq, data, eof)
                .await,
        )
    }

    /// Looks up the current state of a detached command previously started
    /// via [`Self::start_detached_exec_for_lease`]. Returns `None` if
    /// `lease_id` has no active lease on this worker (broadcast no-op, same
    /// convention as [`Self::exec_in_pod_for_lease`]); returns
    /// `Some(PollOutcome::NotFound)` if the lease IS owned by this worker but
    /// `execution_id` is unknown or expired. Completed/failed entries are kept
    /// so repeat polls stay idempotent.
    pub async fn poll_command_execution(&self, lease_id: &LeaseId, execution_id: &str) -> Option<PollOutcome> {
        self.sandbox_for_lease(lease_id).await?;
        Some(self.executions.poll(execution_id).await)
    }
}
