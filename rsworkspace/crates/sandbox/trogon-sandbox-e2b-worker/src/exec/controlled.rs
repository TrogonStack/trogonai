use std::collections::BTreeMap;

use trogon_sandbox_contract::{
    CancelCommandLaunchRequest, CancelCommandLaunchResponse, ExecutionId, LaunchKey, LeaseError, ProcessState,
    ProviderKind, RunCommandRequest, SandboxUserName,
};
use trogon_sandbox_protocol::{
    LaunchFailure, MAX_CUSTODY_ATTEMPTS, VerifiedVerbScope, failed_launch_retry, settle_failed_launch, subjects,
};

use super::abandoned_launch::AbandonedPreparing;
use super::command_owner::CommandOwner;
use super::command_phase::CommandPhase;
use super::command_record::CommandRecord;
use super::constants::{KILL_SCRIPT, RELEASE_SCRIPT};
use super::deadline::Deadline;
use super::e2b_exec::E2bExec;
use super::execution::Execution;
use super::failure::{custody_unavailable, invalid_spec};
use super::launch_fingerprint::LaunchFingerprint;
use super::launch_release::LaunchRelease;
use super::lost_launch::Launcher;
use super::stored_command::StoredCommand;
use crate::LeaseSandbox;
use crate::snapshots::CapturedExecution;

fn pending(message: &str) -> CancelCommandLaunchResponse {
    CancelCommandLaunchResponse::Pending {
        message: message.into(),
    }
}

fn pending_bootstrap() -> LeaseError {
    LeaseError::Backend {
        message: "command launch outcome is pending its original native bootstrap".into(),
    }
}

fn canceled(record: &CommandRecord) -> CancelCommandLaunchResponse {
    CancelCommandLaunchResponse::Canceled {
        execution_id: record
            .execution
            .as_ref()
            .map(|execution| ExecutionId::new(execution.execution_id.clone())),
    }
}

/// The record with cancellation requested, and settled at once when nothing was launched or the launch left nothing.
fn cancellation_requested(record: &CommandRecord) -> CommandRecord {
    let mut next = record.clone();
    next.cancel_requested = true;
    if matches!(next.phase, CommandPhase::Reserved | CommandPhase::Failed) {
        next.phase = CommandPhase::Canceled;
    }
    next
}

impl E2bExec {
    pub(super) async fn start_controlled(
        &self,
        sandbox: &LeaseSandbox,
        request: &RunCommandRequest,
        owner: CommandOwner,
    ) -> Result<ExecutionId, LeaseError> {
        let _gate = self.freeze_executions(request.lease_id.as_str()).await;
        let key = request
            .launch_key
            .as_ref()
            .ok_or_else(|| invalid_spec("launch cancellation requires a launch_key"))?;
        let fingerprint =
            LaunchFingerprint::of(request).map_err(|_| invalid_spec("the command launch cannot be fingerprinted"))?;
        // A launcher that picks up a reservation, including one another launcher made, takes the execution identity of
        // the bootstrap it starts. A `Preparing` record this launcher finds is its own exactly when it carries this
        // identity; any other `Preparing` record is settled only once the guest proves its launcher left nothing.
        let preparing_id = Execution::fresh_id();
        let mut stored = None;
        for _ in 0..MAX_CUSTODY_ATTEMPTS {
            let candidate = match self.command_custody.load(&owner, key).await? {
                Some(stored) => stored,
                None => {
                    let reserved = CommandRecord::reserved(owner.clone(), key.clone(), fingerprint.clone());
                    let Some(stored) = self.command_custody.create(reserved).await? else {
                        continue;
                    };
                    stored
                }
            };
            if candidate.record.phase == CommandPhase::Preparing
                && candidate.record.execution_id.as_ref() == Some(&preparing_id)
            {
                // The preparing write was stored without its reply, or landed after this launcher read the record
                // again.
                return self.end_lost_preparing(candidate).await;
            }
            if candidate.record.phase == CommandPhase::Canceled
                || (candidate.record.phase != CommandPhase::Preparing && candidate.record.cancel_requested)
            {
                return Err(invalid_spec("the command launch was canceled"));
            }
            if candidate.record.fingerprint.as_ref() != Some(&fingerprint) {
                return Err(invalid_spec("launch_key was already used for a different command"));
            }
            if candidate.record.phase == CommandPhase::Preparing {
                // A preparing record this launcher did not write may have been left by a launcher that is gone, or by
                // one whose write landed after its last custody read. Only the guest can prove it started nothing.
                return match self.settle_abandoned_preparing(sandbox, candidate, false).await {
                    Ok(AbandonedPreparing::Settled(CommandPhase::Canceled)) => {
                        Err(invalid_spec("the command launch was canceled"))
                    }
                    Ok(AbandonedPreparing::Settled(_)) => Err(failed_launch_retry()),
                    Ok(AbandonedPreparing::Unproven) => Err(pending_bootstrap()),
                    Err(error) => {
                        tracing::warn!(%error, "could not settle an abandoned preparing command launch");
                        Err(pending_bootstrap())
                    }
                };
            }
            if candidate.record.phase == CommandPhase::Running {
                let execution = candidate.record.execution.as_ref().ok_or_else(custody_unavailable)?;
                self.restore_controlled_execution(sandbox, &owner, execution).await?;
                return Ok(ExecutionId::new(execution.execution_id.clone()));
            }
            if candidate.record.phase == CommandPhase::Failed {
                return Err(failed_launch_retry());
            }
            if candidate.record.phase != CommandPhase::Reserved {
                return Err(pending_bootstrap());
            }
            self.check_fresh_worker_launch()?;
            let mut preparing = candidate.record.clone();
            preparing.phase = CommandPhase::Preparing;
            preparing.execution_id = Some(preparing_id.clone());
            // Another writer may replace the record first, or the write may be stored without its reply or fail with
            // its outcome unknown: the next iteration reads the record again and ends it when it is this launcher's
            // own preparing record.
            if let Ok(Some(owned)) = self.command_custody.replace(&candidate, preparing).await {
                stored = Some(owned);
                break;
            }
        }
        let Some(stored) = stored else {
            // The last attempt's write may have been stored without its reply, so no later iteration read it back.
            if let Some(candidate) = self.command_custody.load(&owner, key).await?
                && candidate.record.phase == CommandPhase::Preparing
                && candidate.record.execution_id.as_ref() == Some(&preparing_id)
            {
                return self.end_lost_preparing(candidate).await;
            }
            return Err(custody_unavailable());
        };
        let execution_id = stored.record.execution_id.clone().ok_or_else(custody_unavailable)?;
        let prepared = match self.check_fresh_worker_launch() {
            Ok(()) => {
                self.prepare_execution(sandbox, request, &execution_id, LaunchRelease::Deferred)
                    .await
            }
            Err(error) => Err(LaunchFailure::NothingLeft(error)),
        };
        let launched = match prepared {
            Ok(execution) => match self
                .bind_launch(&owner, key, &execution_id, &fingerprint, &execution)
                .await
            {
                Ok(bound) if bound.record.cancel_requested => {
                    let _ = self.cancel_controlled_record(sandbox, bound).await;
                    return Err(invalid_spec("the command launch was canceled"));
                }
                Ok(bound) => self
                    .release_launch(sandbox, &execution_id, &execution, bound)
                    .await
                    .map(|()| execution),
                Err(error) => Err(self
                    .withdraw_launch(sandbox, &execution_id, &execution, Launcher::Ended, error)
                    .await),
            },
            Err(failure) => Err(failure),
        };
        let execution = match launched {
            Ok(execution) => execution,
            Err(failure) => {
                // A record that cannot be written keeps its phase: cancellation then answers that a preparing launch is
                // pending, and looks for the process of a bound one.
                if matches!(failure, LaunchFailure::NothingLeft(_))
                    && let Err(error) = settle_failed_launch(&*self.command_custody, stored).await
                {
                    tracing::warn!(%execution_id, %error, "could not record that a command launch failed");
                }
                return Err(failure.into());
            }
        };
        self.remember_execution(sandbox, &request.lease_id, &execution_id, execution)
            .await;
        Ok(execution_id)
    }

    /// Ends the record of a launch whose preparing write was stored without its reply. This launcher alone moved the
    /// record to `Preparing` and started nothing, so only it ends the record; a cancellation that came first still
    /// settles it as canceled.
    async fn end_lost_preparing(&self, current: StoredCommand) -> Result<ExecutionId, LeaseError> {
        match settle_failed_launch(&*self.command_custody, current).await {
            Ok(()) => Err(LeaseError::Backend {
                message: "the command launch was ended after its preparing write lost its reply".into(),
            }),
            Err(error) => {
                tracing::warn!(%error, "could not record that a command launch failed before it started");
                Err(custody_unavailable())
            }
        }
    }

    /// Records that a bound launch runs, and then lets its command start. A failure withdraws the launch.
    async fn release_launch(
        &self,
        sandbox: &LeaseSandbox,
        execution_id: &ExecutionId,
        execution: &Execution,
        bound: StoredCommand,
    ) -> Result<(), LaunchFailure> {
        if let Err(error) = self.record_running(bound).await {
            return Err(self
                .withdraw_launch(sandbox, execution_id, execution, Launcher::Ended, error)
                .await);
        }
        let released = self
            .run_script(
                sandbox,
                &execution.user,
                RELEASE_SCRIPT,
                &[
                    execution.dir.clone(),
                    execution.identity.pid.to_string(),
                    execution.identity.started.to_string(),
                ],
                &BTreeMap::new(),
                None,
            )
            .await;
        match released {
            Ok(()) => Ok(()),
            Err(error) => Err(self
                .withdraw_launch(sandbox, execution_id, execution, Launcher::Releasing, error)
                .await),
        }
    }

    async fn record_running(&self, bound: StoredCommand) -> Result<(), LeaseError> {
        let mut running = bound.record.clone();
        running.phase = CommandPhase::Running;
        if self.command_custody.replace(&bound, running).await?.is_none() {
            return Err(LeaseError::Backend {
                message: "command launch ownership changed before native release".into(),
            });
        }
        self.check_fresh_worker_launch()
    }

    /// Stops and removes the runner of a failed launch, unless its command was released.
    async fn withdraw_launch(
        &self,
        sandbox: &LeaseSandbox,
        execution_id: &ExecutionId,
        execution: &Execution,
        launcher: Launcher,
        failure: LeaseError,
    ) -> LaunchFailure {
        match self
            .settle_lost_launch(sandbox, &execution.user, &execution.dir, launcher)
            .await
        {
            Ok(None) => LaunchFailure::NothingLeft(failure),
            Ok(Some(_)) => LaunchFailure::Unproven(failure),
            Err(error) => {
                tracing::warn!(%execution_id, %error, "could not withdraw a failed command launch");
                LaunchFailure::Unproven(failure)
            }
        }
    }

    /// Records the native process a preparing launch started, so cancellation can find exactly it.
    async fn bind_launch(
        &self,
        owner: &CommandOwner,
        key: &LaunchKey,
        execution_id: &ExecutionId,
        fingerprint: &LaunchFingerprint,
        execution: &Execution,
    ) -> Result<StoredCommand, LeaseError> {
        let captured = CapturedExecution {
            execution_id: execution_id.to_string(),
            user: SandboxUserName::new(execution.user.clone()).map_err(|_| custody_unavailable())?,
            identity: execution.identity,
            max_output_bytes: execution.max_output_bytes as u64,
            deadline: Some(execution.deadline.capture().await?),
        };
        for _ in 0..MAX_CUSTODY_ATTEMPTS {
            let current = self
                .command_custody
                .load(owner, key)
                .await?
                .ok_or_else(custody_unavailable)?;
            if current.record.phase != CommandPhase::Preparing
                || current.record.execution_id.as_ref() != Some(execution_id)
                || current.record.fingerprint.as_ref() != Some(fingerprint)
            {
                return Err(custody_unavailable());
            }
            let mut next = current.record.clone();
            next.phase = CommandPhase::Bound;
            next.execution = Some(captured.clone());
            if let Some(stored) = self.command_custody.replace(&current, next).await? {
                return Ok(stored);
            }
        }
        Err(custody_unavailable())
    }

    async fn restore_controlled_execution(
        &self,
        sandbox: &LeaseSandbox,
        owner: &CommandOwner,
        captured: &CapturedExecution,
    ) -> Result<(), LeaseError> {
        let execution_id = ExecutionId::new(captured.execution_id.clone());
        if self.execution(&owner.lease_id, &execution_id).await.is_some() {
            return Ok(());
        }
        let mut execution = Self::controlled_execution(owner, captured);
        let state = self.process_state(sandbox, &execution).await?;
        execution.deadline = Deadline::restore(captured.deadline.as_ref(), state)?;
        self.remember_execution(sandbox, &owner.lease_id, &execution_id, execution)
            .await;
        Ok(())
    }

    fn controlled_execution(owner: &CommandOwner, captured: &CapturedExecution) -> Execution {
        Execution {
            lease_id: owner.lease_id.clone(),
            dir: captured.directory(),
            user: captured.user.as_str().into(),
            identity: captured.identity,
            max_output_bytes: usize::try_from(captured.max_output_bytes).unwrap_or(usize::MAX),
            deadline: Deadline::Lease,
        }
    }

    pub(super) async fn cancel_controlled(
        &self,
        sandbox: &LeaseSandbox,
        request: &CancelCommandLaunchRequest,
        owner: CommandOwner,
    ) -> CancelCommandLaunchResponse {
        for _ in 0..MAX_CUSTODY_ATTEMPTS {
            let stored = match self.command_custody.load(&owner, &request.launch_key).await {
                Ok(Some(stored)) => stored,
                Ok(None) => {
                    let record = CommandRecord::canceled_before_start(owner.clone(), request.launch_key.clone());
                    match self.command_custody.create(record).await {
                        Ok(Some(stored)) => return canceled(&stored.record),
                        Ok(None) => continue,
                        Err(_) => return pending("durable cancellation intent could not be established"),
                    }
                }
                Err(_) => return pending("command ownership or durable custody could not be established"),
            };
            let stored = if stored.record.cancel_requested {
                stored
            } else {
                match self
                    .command_custody
                    .replace(&stored, cancellation_requested(&stored.record))
                    .await
                {
                    Ok(Some(stored)) => stored,
                    Ok(None) => continue,
                    Err(_) => return pending("durable cancellation intent could not be established"),
                }
            };
            if stored.record.phase == CommandPhase::Canceled {
                return canceled(&stored.record);
            }
            if stored.record.execution.is_none() {
                if stored.record.phase != CommandPhase::Preparing {
                    return pending("the original native bootstrap has not established exact process custody");
                }
                // A launch that still holds the lease gate is live, so its preparing record is not abandoned yet.
                let gate = self.execution_gate(&request.lease_id).await;
                let Ok(_gate) = gate.try_lock_owned() else {
                    return pending("the original native bootstrap has not established exact process custody");
                };
                let stored = match self.command_custody.load(&owner, &request.launch_key).await {
                    Ok(Some(stored)) => stored,
                    Ok(None) => return pending("durable command custody became unavailable"),
                    Err(_) => return pending("command ownership or durable custody could not be established"),
                };
                if stored.record.phase == CommandPhase::Canceled {
                    return canceled(&stored.record);
                }
                if stored.record.execution.is_some() {
                    return self.cancel_controlled_record(sandbox, stored).await;
                }
                if stored.record.phase != CommandPhase::Preparing {
                    return pending("the original native bootstrap has not established exact process custody");
                }
                return match self.settle_abandoned_preparing(sandbox, stored, true).await {
                    Ok(AbandonedPreparing::Settled(CommandPhase::Canceled)) => {
                        CancelCommandLaunchResponse::Canceled { execution_id: None }
                    }
                    Ok(AbandonedPreparing::Unproven) => {
                        pending("the original native bootstrap has not established exact process custody")
                    }
                    Ok(AbandonedPreparing::Settled(_)) => pending("native completion could not be durably settled"),
                    Err(error) => {
                        tracing::warn!(%error, "could not settle an abandoned preparing command cancellation");
                        pending("native completion could not be durably settled")
                    }
                };
            }
            let _gate = self.freeze_executions(request.lease_id.as_str()).await;
            return self.cancel_controlled_record(sandbox, stored).await;
        }
        pending("command custody is changing concurrently")
    }

    async fn cancel_controlled_record(
        &self,
        sandbox: &LeaseSandbox,
        mut stored: StoredCommand,
    ) -> CancelCommandLaunchResponse {
        for _ in 0..MAX_CUSTODY_ATTEMPTS {
            if stored.record.phase == CommandPhase::Canceled {
                return canceled(&stored.record);
            }
            if let Some(captured) = stored.record.execution.as_ref() {
                let execution = Self::controlled_execution(&stored.record.owner, captured);
                let Ok(state) = self.proven_state(sandbox, &execution).await else {
                    return pending("exact native command identity could not be confirmed");
                };
                if state == Some(ProcessState::Running) {
                    let stopped = self
                        .run_script(
                            sandbox,
                            &execution.user,
                            KILL_SCRIPT,
                            &[
                                execution.dir.clone(),
                                "KILL".into(),
                                execution.identity.pid.to_string(),
                                execution.identity.started.to_string(),
                            ],
                            &BTreeMap::new(),
                            None,
                        )
                        .await;
                    if stopped.is_err() {
                        return pending("exact native cancellation remains unconfirmed");
                    }
                }
                // A runner that never got its release, or was killed, leaves no exit status.
                if !matches!(
                    self.proven_state(sandbox, &execution).await,
                    Ok(None | Some(ProcessState::Exited { .. }))
                ) {
                    return pending("native completion could not be confirmed");
                }
                let mut next = stored.record.clone();
                next.phase = CommandPhase::Canceled;
                match self.command_custody.replace(&stored, next).await {
                    Ok(Some(next)) => return canceled(&next.record),
                    Ok(None) => {}
                    Err(_) => return pending("native completion could not be durably settled"),
                }
            } else {
                return pending("the original native bootstrap has not established exact process custody");
            }
            match self
                .command_custody
                .load(&stored.record.owner, &stored.record.launch_key)
                .await
            {
                Ok(Some(next)) => stored = next,
                _ => return pending("durable command custody became unavailable"),
            }
        }
        pending("command custody is changing concurrently")
    }

    pub async fn handle_cancel_command_launch_with_scope(
        &self,
        sandbox: &LeaseSandbox,
        request: &CancelCommandLaunchRequest,
        scope: &VerifiedVerbScope,
        payload: &[u8],
    ) -> CancelCommandLaunchResponse {
        let subject = subjects::provider_cancel_command_launch(ProviderKind::E2b, &request.lease_id);
        match Self::command_owner(sandbox, &request.lease_id, &subject, request, scope, payload) {
            Ok(owner) => self.cancel_controlled(sandbox, request, owner).await,
            Err(error) => CancelCommandLaunchResponse::Denied(error),
        }
    }
}
