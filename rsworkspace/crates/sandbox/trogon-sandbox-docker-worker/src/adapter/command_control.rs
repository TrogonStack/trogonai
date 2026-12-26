use trogon_sandbox_providers::BoundedDocker;

use super::*;
use crate::adapter::constants::MAX_FAMILY_MEMBERS;

impl DockerWorkerProvider {
    /// Retrieves the status of a command previously started via
    /// [`Self::run_command_for_lease_detached`]. Returns `None` if
    /// `execution_id` is unknown to this worker (never started here, or the
    /// worker process restarted since) or belongs to a different lease.
    ///
    /// A command whose exit is confirmed never polls as running. The poll
    /// gives its collector until [`OUTPUT_SETTLE_GRACE`] after the exit to
    /// record the output, then answers with the exit code and an empty output
    /// marked truncated. A later poll returns the output once it is collected.
    pub async fn poll_command_for_lease(
        &self,
        lease_id: &LeaseId,
        execution_id: &ExecutionId,
    ) -> Option<PollCommandResponse> {
        let collecting = match self.executions.lock().await.get(execution_id) {
            Some(ExecutionState::Running {
                lease_id: owner,
                task: Some(task),
                exit: Some(exit),
                ..
            }) if owner == lease_id => Some((task.clone(), exit.settle_by)),
            _ => None,
        };
        if let Some((task, settle_by)) = collecting {
            let _ = tokio::time::timeout_at(settle_by, task.join()).await;
        }
        match self.executions.lock().await.get(execution_id) {
            Some(state) if state.lease_id() != lease_id => None,
            Some(
                ExecutionState::Running {
                    collector_error: Some(message),
                    ..
                }
                | ExecutionState::Running {
                    uncertainty: Some(message),
                    ..
                },
            ) => Some(PollCommandResponse::Denied(LeaseError::Backend {
                message: message.clone(),
            })),
            Some(ExecutionState::Running { exit: Some(exit), .. }) => {
                Some(PollCommandResponse::Completed(CommandOutput {
                    exit_code: exit.exit_code,
                    truncated: OutputTruncation::Truncated,
                    ..Default::default()
                }))
            }
            Some(ExecutionState::Running { exit: None, .. }) => Some(PollCommandResponse::Running),
            Some(ExecutionState::Completed { output, .. }) => Some(PollCommandResponse::Completed(output.clone())),
            None => None,
        }
    }

    /// Lists the named or probed processes `lease_id` started, with whether
    /// each still runs. Ordered by execution id (start order).
    pub async fn list_processes_for_lease(&self, lease_id: &LeaseId) -> ListProcessesResponse {
        let metas: Vec<(ExecutionId, ProcessMeta)> = {
            let processes = self.processes.lock().await;
            let mut v: Vec<_> = processes
                .iter()
                .filter(|(_, m)| m.lease_id == *lease_id)
                .map(|(id, m)| (id.clone(), m.clone()))
                .collect();
            v.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
            v
        };
        let executions = self.executions.lock().await;
        let processes = metas
            .into_iter()
            .map(|(execution_id, meta)| {
                let state = executions
                    .get(&execution_id)
                    .and_then(ExecutionState::exit_code)
                    .map_or(ProcessState::Running, |exit_code| ProcessState::Exited { exit_code });
                ProcessInfo {
                    execution_id,
                    name: meta.name,
                    readiness: meta.readiness,
                    state,
                }
            })
            .collect();
        ListProcessesResponse::Processes { processes }
    }

    /// Waits up to `timeout` for the readiness probe of `execution_id`.
    /// A process that exits before its probe passes is
    /// [`WaitReadyResponse::Failed`]; an output probe that matched before the
    /// process exited still counts as ready.
    pub async fn wait_ready_for_lease(
        &self,
        lease_id: &LeaseId,
        execution_id: &ExecutionId,
        timeout: Duration,
    ) -> WaitReadyResponse {
        let meta = match self.processes.lock().await.get(execution_id) {
            Some(m) if m.lease_id == *lease_id => m.clone(),
            _ => return WaitReadyResponse::NotFound,
        };
        let Some(probe) = meta.readiness.clone() else {
            return WaitReadyResponse::NoProbe;
        };
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let exited = match self.executions.lock().await.get(execution_id) {
                Some(state) => state.exit_code(),
                None => return WaitReadyResponse::NotFound,
            };
            let ready = match &probe {
                ReadinessProbe::OutputContains { needle } => meta.tap.contains(needle.as_str().as_bytes()),
                ReadinessProbe::TcpPort { port } if exited.is_none() => {
                    self.tcp_port_listening(&meta.container_id, port.get()).await
                }
                ReadinessProbe::TcpPort { .. } => false,
            };
            if ready {
                return WaitReadyResponse::Ready;
            }
            if let Some(exit_code) = exited {
                return WaitReadyResponse::Failed { exit_code };
            }
            if tokio::time::Instant::now() >= deadline {
                return WaitReadyResponse::NotReady;
            }
            tokio::time::sleep(READY_POLL_INTERVAL).await;
        }
    }

    pub(super) async fn tcp_port_listening(&self, container_id: &str, port: u16) -> bool {
        let command = vec![
            "sh".to_string(),
            "-c".to_string(),
            TCP_LISTEN_SCRIPT.to_string(),
            "sh".to_string(),
            format!("{port:04X}"),
        ];
        matches!(
            Self::exec_collect(
                &self.docker,
                container_id,
                command,
                None,
                &std::collections::BTreeMap::new(),
                ExecStdin::None,
                None,
                None,
                None,
                OutputRetention::Buffer,
            )
            .await,
            Ok(out) if out.exit_code == 0
        )
    }

    /// Sends `signal` to the process behind a detached command execution
    /// previously started via [`Self::run_command_for_lease_detached`].
    ///
    /// Looks up `execution_id`'s tracked state: a completed execution
    /// returns [`KillCommandResponse::AlreadyCompleted`], an unknown one (or
    /// one owned by another lease) returns [`KillCommandResponse::NotFound`],
    /// and a running one is signaled, returning
    /// [`KillCommandResponse::Signaled`] once the kill exec itself has run
    /// (regardless of the signaled process's own exit code); for SIGKILL,
    /// only once the engine also reports the exec exited. That exit is
    /// recorded at once. This method does not write
    /// `ExecutionState::Completed` itself; the original detached task does,
    /// once it has collected the output.
    pub async fn kill_command_for_lease(
        &self,
        lease_id: &LeaseId,
        execution_id: &ExecutionId,
        signal: UnixSignal,
    ) -> KillCommandResponse {
        let controlled = self.controlled_executions.lock().await.get(execution_id).cloned();
        if let Some(controlled) = controlled {
            if controlled.owner.lease_id != *lease_id {
                return KillCommandResponse::NotFound;
            }
            return self.kill_controlled(&controlled, signal).await;
        }
        let state = self.executions.lock().await.get(execution_id).cloned();
        let (exec_id, container_id) = match state {
            None => return KillCommandResponse::NotFound,
            Some(state) if state.lease_id() != lease_id => return KillCommandResponse::NotFound,
            Some(state) => {
                let finished = state.exit_code().is_some();
                // A family that overflowed the tracking bound may have an untracked survivor: an
                // empty tracked family certifies nothing, so the command must not answer
                // already-completed while the overflow stands.
                if finished && state.family().is_empty() && !state.family_overflow() {
                    return KillCommandResponse::AlreadyCompleted;
                }
                let container_id = state.container_id().to_string();
                let exec_id = match &state {
                    ExecutionState::Running {
                        exec_id: Some(exec_id), ..
                    } => Some(exec_id.clone()),
                    ExecutionState::Completed { exec_id, .. } => exec_id.clone(),
                    ExecutionState::Running { exec_id: None, .. } => {
                        match Self::wait_for_exec_id(&self.executions, execution_id).await {
                            Some(exec_id) => Some(exec_id),
                            None if finished => None,
                            None => return KillCommandResponse::NotFound,
                        }
                    }
                };
                match exec_id {
                    Some(exec_id) => (exec_id, container_id),
                    // The exec is gone but its family overflowed the tracking bound: an untracked
                    // process may remain, which no signal through the exec can reach — say so
                    // instead of certifying the command completed.
                    None if state.family_overflow() => {
                        return KillCommandResponse::Denied(LeaseError::Backend {
                            message:
                                "the command's family exceeded the tracking bound; an untracked process may remain"
                                    .into(),
                        });
                    }
                    None => return KillCommandResponse::AlreadyCompleted,
                }
            }
        };

        match Self::signal_exec(
            &self.docker,
            &container_id,
            &exec_id,
            &self.executions,
            execution_id,
            signal,
            KILL_APPEAR_LIMIT,
        )
        .await
        {
            SignalOutcome::Signaled => {
                if signal == UnixSignal::Kill {
                    match Self::wait_exec_exit_code(&self.docker, &exec_id).await {
                        Ok(exit_code) => Self::record_confirmed_exit(&self.executions, execution_id, exit_code).await,
                        Err(error) => {
                            let message = format!("signal sent but termination is unconfirmed: {error}");
                            Self::record_uncertainty(&self.executions, execution_id, message.clone()).await;
                            return KillCommandResponse::Denied(LeaseError::Backend { message });
                        }
                    }
                }
                KillCommandResponse::Signaled
            }
            SignalOutcome::Gone(exit_code) => {
                Self::record_confirmed_exit(&self.executions, execution_id, exit_code).await;
                // The exec ended, but a family that overflowed the tracking bound may have an
                // untracked survivor: an empty tracked family certifies nothing, so completion is
                // not confirmed while the overflow stands.
                if self.family_overflowed(execution_id).await {
                    return KillCommandResponse::Denied(LeaseError::Backend {
                        message: "the command's family exceeded the tracking bound; an untracked process may remain"
                            .into(),
                    });
                }
                KillCommandResponse::AlreadyCompleted
            }
            SignalOutcome::Uncertain(message) => {
                Self::record_uncertainty(&self.executions, execution_id, message.clone()).await;
                KillCommandResponse::Denied(LeaseError::Backend { message })
            }
        }
    }

    /// Waits up to `limit` for `execution_id` to be recorded as ended.
    pub(super) async fn wait_completed(&self, execution_id: &ExecutionId, limit: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            match self.executions.lock().await.get(execution_id) {
                Some(state) if state.exit_code().is_none() => {}
                _ => return true,
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(STOP_POLL_INTERVAL).await;
        }
    }

    /// Whether the execution's family overflowed the tracking bound, read fresh from the state.
    async fn family_overflowed(&self, execution_id: &ExecutionId) -> bool {
        self.executions
            .lock()
            .await
            .get(execution_id)
            .is_some_and(ExecutionState::family_overflow)
    }

    /// Waits up to `limit` for `execution_id` to end and for every process a
    /// signal scan last saw alive to be gone. The exec can end while a
    /// descendant that cleared its environment still runs, so the exec exit
    /// alone is not a confirmed stop.
    async fn wait_terminated(&self, execution_id: &ExecutionId, limit: Duration) -> Result<bool, String> {
        let deadline = tokio::time::Instant::now() + limit;
        let mut pause = STOP_POLL_INTERVAL;
        loop {
            let snapshot = {
                let executions = self.executions.lock().await;
                executions.get(execution_id).map(|state| {
                    (
                        state.exit_code(),
                        state.container_id().to_string(),
                        state.family().to_vec(),
                    )
                })
            };
            let Some((exit_code, container_id, family)) = snapshot else {
                return Ok(true);
            };
            if exit_code.is_some() {
                // A family that overflowed the tracking bound may have an untracked survivor: an
                // empty tracked family certifies nothing, so the stop escalates instead of settling.
                // The overflow is read fresh at the decision, so a scan that recorded one
                // concurrently with the snapshot is never missed.
                if family.is_empty() && !self.family_overflowed(execution_id).await {
                    return Ok(true);
                }
                let discovered = match tokio::time::timeout_at(
                    deadline,
                    Self::discover_family(&self.docker, &container_id, execution_id, &family),
                )
                .await
                {
                    Ok(result) => {
                        result.map_err(|error| format!("cannot confirm command process tree ended: {error}"))?
                    }
                    // A stalled discovery must not hold the stop past its grace:
                    // report not-yet-terminated so the caller escalates.
                    Err(_) => return Ok(false),
                };
                let current = Self::commit_family(&self.executions, execution_id, &family, discovered).await;
                // Re-read the overflow after the commit: a concurrent scan may have recorded one
                // while this discovery ran, and an empty tracked family still certifies nothing.
                if current.is_empty() && !self.family_overflowed(execution_id).await {
                    return Ok(true);
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(false);
            }
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(SIGNAL_RESCAN_MAX);
        }
    }

    /// Replaces only the identities `checked` covers, preserving any identity a
    /// concurrent scan discovered, and adds the survivors this scan observed.
    /// Returns the resulting family, so a decision can be based on current
    /// evidence rather than only on the survivor list this caller saw.
    async fn commit_family(
        executions: &Mutex<HashMap<ExecutionId, ExecutionState>>,
        execution_id: &ExecutionId,
        checked: &[FamilyMember],
        survivors: Vec<FamilyMember>,
    ) -> Vec<FamilyMember> {
        let mut executions = executions.lock().await;
        let Some(state) = executions.get_mut(execution_id) else {
            return Vec::new();
        };
        let mut current: Vec<_> = state
            .family()
            .iter()
            .copied()
            .filter(|member| !checked.contains(member))
            .collect();
        let mut overflow = false;
        for survivor in survivors {
            if current.contains(&survivor) {
                continue;
            }
            if current.len() >= MAX_FAMILY_MEMBERS {
                // A live survivor cannot be tracked: record the overflow, so an empty tracked
                // family is never read as the whole tree ending while the survivor may still run.
                overflow = true;
                break;
            }
            current.push(survivor);
        }
        if overflow {
            state.set_family_overflow();
        }
        state.set_family(current.clone());
        current
    }

    /// Discovers the execution's live family without signaling it, using the
    /// same marker and parent walk as the signal script but `kill -0` for
    /// existence checks. The result includes descendants a previous scan never
    /// recorded, so a stop's grace period does not mistake old identities
    /// disappearing for the whole tree ending.
    async fn discover_family(
        docker: &Docker,
        container_id: &str,
        execution_id: &ExecutionId,
        tracked: &[FamilyMember],
    ) -> anyhow::Result<Vec<FamilyMember>> {
        if tracked.is_empty() {
            return Ok(Vec::new());
        }
        let mut script = vec![
            "sh".to_string(),
            "-c".to_string(),
            SIGNAL_BY_MARKER_SCRIPT.to_string(),
            "sh".to_string(),
            format!("{EXECUTION_ID_ENV}={execution_id}"),
            "0".to_string(),
        ];
        script.extend(tracked.iter().map(|member| member.token()));
        let output = Self::exec_collect(
            docker,
            container_id,
            script,
            None,
            &std::collections::BTreeMap::new(),
            ExecStdin::None,
            Some(SIGNAL_EXEC_USER),
            None,
            None,
            OutputRetention::Buffer,
        )
        .await?;
        if output.exit_code != 0 && output.exit_code != 1 {
            anyhow::bail!("family discovery exited {}", output.exit_code);
        }
        parse_family_output(&output.stdout)
            .map_err(|error| anyhow::anyhow!("family discovery output is invalid: {error}"))
    }

    /// Ends a detached command gracefully: SIGTERM, then SIGKILL when it is
    /// still running after `grace`. The reply names the signal that ended it.
    /// After SIGKILL the reply waits for the engine to confirm the exit, not
    /// for the collector to record the output. A poll after it reports the
    /// command ended.
    /// A completed execution is [`StopCommandResponse::AlreadyCompleted`]; an
    /// unknown one, or one owned by another lease, is
    /// [`StopCommandResponse::NotFound`].
    pub async fn stop_command_for_lease(
        &self,
        lease_id: &LeaseId,
        execution_id: &ExecutionId,
        grace: Duration,
    ) -> StopCommandResponse {
        match self
            .kill_command_for_lease(lease_id, execution_id, UnixSignal::Term)
            .await
        {
            KillCommandResponse::NotFound => return StopCommandResponse::NotFound,
            KillCommandResponse::AlreadyCompleted => return StopCommandResponse::AlreadyCompleted,
            KillCommandResponse::Denied(e) => return StopCommandResponse::Denied(e),
            KillCommandResponse::Signaled => {}
        }
        match self.wait_terminated(execution_id, grace).await {
            Ok(true) => {
                return StopCommandResponse::Stopped {
                    signal: StopSignal::Term,
                };
            }
            Ok(false) => {}
            Err(message) => return StopCommandResponse::Denied(LeaseError::Backend { message }),
        }
        match self
            .kill_command_for_lease(lease_id, execution_id, UnixSignal::Kill)
            .await
        {
            // The kill confirmed the command ended: the engine reported its exec exited, or the
            // supervisor of a controlled command reported its processes gone. The record of its
            // output may land later; on a loaded engine its collector lags by seconds (#3170).
            KillCommandResponse::Signaled => StopCommandResponse::Stopped {
                signal: StopSignal::Kill,
            },
            // It exited between the two signals, which still counts as ended
            // by the grace-period SIGTERM.
            KillCommandResponse::AlreadyCompleted => StopCommandResponse::Stopped {
                signal: StopSignal::Term,
            },
            KillCommandResponse::NotFound => StopCommandResponse::NotFound,
            KillCommandResponse::Denied(e) => StopCommandResponse::Denied(e),
        }
    }

    /// Runs a detached command again from the request it started with, under
    /// a new execution id. A command still running is stopped first with
    /// `grace`. A named process keeps its name and readiness probe, so
    /// `wait_ready` on the new execution id re-probes it.
    pub async fn restart_command_for_lease(
        &self,
        lease_id: &LeaseId,
        execution_id: &ExecutionId,
        grace: Duration,
    ) -> RestartCommandResponse {
        let launch = match self.launches.lock().await.get(execution_id) {
            Some(l) if l.lease_id == *lease_id => l.clone(),
            _ => return RestartCommandResponse::NotFound,
        };
        match self.stop_command_for_lease(lease_id, execution_id, grace).await {
            StopCommandResponse::Stopped { .. } | StopCommandResponse::AlreadyCompleted => {}
            StopCommandResponse::NotFound => return RestartCommandResponse::NotFound,
            StopCommandResponse::Unsupported => return RestartCommandResponse::Unsupported,
            StopCommandResponse::Denied(e) => return RestartCommandResponse::Denied(e),
        }
        if let Some(request) = launch.controlled_request {
            return match self.restart_controlled(lease_id, execution_id, *request).await {
                Ok(started) => RestartCommandResponse::Restarted {
                    execution_id: started.execution_id,
                },
                Err(error) => RestartCommandResponse::Denied(error),
            };
        }
        let env = match CommandEnv::new(launch.env) {
            Ok(env) => env,
            Err(error) => {
                return RestartCommandResponse::Denied(LeaseError::InvalidSpec {
                    reason: error.to_string(),
                });
            }
        };
        match self
            .run_command_for_lease_detached_redacting(
                lease_id,
                launch.command,
                launch.cwd,
                &env,
                launch.timeout_seconds,
                launch.run_as_user.as_ref(),
                StreamedOutput::from(launch.stream_output),
                launch.stdin_mode,
                launch.retention,
                launch.deadline,
                launch.max_output_bytes,
                launch.process,
                launch.redaction,
            )
            .await
        {
            Ok(execution_id) => RestartCommandResponse::Restarted { execution_id },
            Err(e) => RestartCommandResponse::Denied(LeaseError::Backend {
                message: format!("restart failed: {e}"),
            }),
        }
    }

    /// Kills the process tree of an execution whose deadline passed. Used by
    /// both the synchronous and detached paths so a timeout never leaves the
    /// exec running.
    ///
    /// `command` is the execution's own future, which creates and starts the
    /// exec and records its id. A deadline can fire before that happens, so
    /// this keeps polling `command` until the id is recorded; waiting without
    /// polling it would never see the id.
    pub(super) async fn kill_timed_out_exec<F>(
        docker: &Docker,
        container_id: &str,
        executions: &Arc<Mutex<HashMap<ExecutionId, ExecutionState>>>,
        execution_id: &ExecutionId,
        command: std::pin::Pin<&mut F>,
    ) -> anyhow::Result<TimeoutCleanup>
    where
        F: std::future::Future<Output = anyhow::Result<CommandOutput>>,
    {
        if let Some(output) = Self::drive_until_exec_started(command, executions, execution_id).await {
            return Ok(TimeoutCleanup::Finished(output));
        }
        let exec_id = Self::wait_for_exec_id(executions, execution_id)
            .await
            .ok_or_else(|| anyhow::anyhow!("Docker exec identity is unconfirmed"))?;
        // An exec that already ended still needs its marker scan to find and signal descendants that
        // outlived its main process. Run that scan after answering, so a loaded engine's scan cannot
        // push the deadline reply past the caller's grace period; the scan records its result in the
        // execution state while that state still exists.
        if let Ok(inspect) = docker.bounded_inspect_exec(&exec_id).await
            && let Some(exit_code) = ended_exit_code(&inspect)
        {
            let docker = docker.clone();
            let container_id = container_id.to_owned();
            let scan_exec_id = exec_id.clone();
            let executions = Arc::clone(executions);
            let execution_id = execution_id.clone();
            tokio::spawn(async move {
                match Self::signal_exec(
                    &docker,
                    &container_id,
                    &scan_exec_id,
                    &executions,
                    &execution_id,
                    UnixSignal::Kill,
                    DEADLINE_APPEAR_LIMIT,
                )
                .await
                {
                    SignalOutcome::Signaled => {
                        Self::record_confirmed_exit(&executions, &execution_id, exit_code).await;
                    }
                    SignalOutcome::Gone(ended) => {
                        Self::record_confirmed_exit(&executions, &execution_id, ended).await;
                    }
                    SignalOutcome::Uncertain(message) => {
                        warn!(
                            exec_id = %scan_exec_id,
                            %message,
                            "descendant scan after the command deadline was unconfirmed"
                        );
                        Self::record_uncertainty(&executions, &execution_id, message).await;
                    }
                }
            });
            return Ok(TimeoutCleanup::Exited(exit_code));
        }
        match Self::signal_exec(
            docker,
            container_id,
            &exec_id,
            executions,
            execution_id,
            UnixSignal::Kill,
            DEADLINE_APPEAR_LIMIT,
        )
        .await
        {
            SignalOutcome::Gone(exit_code) => Ok(TimeoutCleanup::Exited(exit_code)),
            SignalOutcome::Signaled => Self::wait_exec_exit_code(docker, &exec_id)
                .await
                .map(|_| TimeoutCleanup::Killed),
            SignalOutcome::Uncertain(message) => Err(anyhow::anyhow!(message)),
        }
    }

    /// Polls `command` until its exec has recorded an id or the execution is no
    /// longer running. `Some` when `command` finished first. Bounded by the
    /// engine's own request timeouts on creating and starting the exec.
    async fn drive_until_exec_started<F>(
        mut command: std::pin::Pin<&mut F>,
        executions: &Mutex<HashMap<ExecutionId, ExecutionState>>,
        execution_id: &ExecutionId,
    ) -> Option<anyhow::Result<CommandOutput>>
    where
        F: std::future::Future<Output = anyhow::Result<CommandOutput>>,
    {
        loop {
            if !matches!(
                executions.lock().await.get(execution_id),
                Some(ExecutionState::Running { exec_id: None, .. })
            ) {
                return None;
            }
            tokio::select! {
                output = command.as_mut() => return Some(output),
                () = tokio::time::sleep(EXEC_ID_POLL_INTERVAL) => {}
            }
        }
    }

    /// Polls for the exec id of a running execution that has not recorded
    /// one yet, for as long as its launch task is still starting the exec.
    /// That start is bounded by the command deadline and the engine's own
    /// request timeouts, so a slow engine delays the answer instead of
    /// losing a live command. `None` when the execution finished or vanished,
    /// or its launch task ended without recording an id.
    pub(super) async fn wait_for_exec_id(
        executions: &Mutex<HashMap<ExecutionId, ExecutionState>>,
        execution_id: &ExecutionId,
    ) -> Option<String> {
        loop {
            match executions.lock().await.get(execution_id) {
                Some(ExecutionState::Running {
                    exec_id: Some(exec_id), ..
                }) => return Some(exec_id.clone()),
                Some(ExecutionState::Running {
                    exec_id: None, task, ..
                }) => {
                    if task.as_ref().is_some_and(|task| task.is_finished()) {
                        return None;
                    }
                }
                _ => return None,
            }
            tokio::time::sleep(EXEC_ID_POLL_INTERVAL).await;
        }
    }

    /// Signals every process in the container whose environment carries the
    /// execution's marker and every descendant of those processes, including
    /// descendants that cleared their environment. Survivors are pinned by
    /// PID and start time in the execution's state, so a later signal can still
    /// reach them after they were reparented and lost the marker.
    ///
    /// The engine answers an exec start, and reports the exec running, before
    /// its process exists, so a scan that matches nothing proves nothing on its
    /// own. The scan repeats until it matches, the engine reports the exec
    /// ended, or `appear_limit` passes. The pid the engine reports is no
    /// substitute: it belongs to the engine host's PID namespace.
    pub(super) async fn signal_exec(
        docker: &Docker,
        container_id: &str,
        exec_id: &str,
        executions: &Mutex<HashMap<ExecutionId, ExecutionState>>,
        execution_id: &ExecutionId,
        signal: UnixSignal,
        appear_limit: Duration,
    ) -> SignalOutcome {
        let deadline = tokio::time::Instant::now() + appear_limit;
        let mut pause = SIGNAL_RESCAN_INTERVAL;
        loop {
            let tracked = {
                let executions = executions.lock().await;
                executions
                    .get(execution_id)
                    .map(|state| state.family().to_vec())
                    .unwrap_or_default()
            };
            let mut script = vec![
                "sh".to_string(),
                "-c".to_string(),
                SIGNAL_BY_MARKER_SCRIPT.to_string(),
                "sh".to_string(),
                format!("{EXECUTION_ID_ENV}={execution_id}"),
                signal.as_str().to_string(),
            ];
            script.extend(tracked.iter().copied().map(FamilyMember::token));
            let scan = Self::exec_collect(
                docker,
                container_id,
                script,
                None,
                &std::collections::BTreeMap::new(),
                ExecStdin::None,
                Some(SIGNAL_EXEC_USER),
                None,
                None,
                OutputRetention::Buffer,
            )
            .await;
            let failure = match scan {
                Ok(output) => match classify_signal_scan(signal, output.exit_code, &output.stdout) {
                    SignalScan::Signaled { survivors } => {
                        let current = Self::commit_family(executions, execution_id, &tracked, survivors).await;
                        if signal == UnixSignal::Kill && !current.is_empty() {
                            let message = format!("{} process(es) of the command remain after SIGKILL", current.len());
                            warn!(exec_id, message, "could not signal exec");
                            return SignalOutcome::Uncertain(message);
                        }
                        return SignalOutcome::Signaled;
                    }
                    SignalScan::Nothing => {
                        let current = Self::commit_family(executions, execution_id, &tracked, Vec::new()).await;
                        if !current.is_empty() {
                            let message = format!(
                                "{} process(es) of the command were discovered while scanning",
                                current.len()
                            );
                            warn!(exec_id, message, "could not signal exec");
                            return SignalOutcome::Uncertain(message);
                        }
                        None
                    }
                    SignalScan::RetiredUnprovable => {
                        // The shell scan never produces this — only the sealed retirement census
                        // does — so reaching it here is an anomaly the caller must treat as
                        // uncertainty rather than a delivered signal.
                        return SignalOutcome::Uncertain(
                            "the sealed retirement census reported an unprovable family".into(),
                        );
                    }
                    SignalScan::Unconfirmed { message, survivors } => {
                        // A failed parse proves nothing about the tracked family; keep
                        // it as is. A scan that named survivors still updates them.
                        if !survivors.is_empty() {
                            Self::commit_family(executions, execution_id, &tracked, survivors).await;
                        }
                        warn!(exec_id, message, "could not signal exec");
                        return SignalOutcome::Uncertain(message);
                    }
                },
                Err(error) => Some(format!("signal command failed: {error}")),
            };
            if let Some(message) = &failure {
                let current = executions
                    .lock()
                    .await
                    .get(execution_id)
                    .map(|state| state.family().to_vec())
                    .unwrap_or_default();
                if !current.is_empty() {
                    warn!(exec_id, message, "could not signal exec");
                    return SignalOutcome::Uncertain(message.clone());
                }
            }
            match docker.bounded_inspect_exec(exec_id).await {
                Ok(inspect) => {
                    if let Some(exit_code) = ended_exit_code(&inspect) {
                        return SignalOutcome::Gone(exit_code);
                    }
                }
                Err(error) => {
                    warn!(exec_id, %error, "inspect_exec failed while signaling exec");
                    return SignalOutcome::Uncertain(format!("cannot inspect command for signaling: {error}"));
                }
            }
            if let Some(message) = failure {
                warn!(exec_id, message, "could not signal exec");
                return SignalOutcome::Uncertain(message);
            }
            if tokio::time::Instant::now() >= deadline {
                return SignalOutcome::Uncertain(format!(
                    "no process of the command appeared within {}s, and the engine does not report it ended",
                    appear_limit.as_secs()
                ));
            }
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(SIGNAL_RESCAN_MAX);
        }
    }

    /// Delivers one stdin write to an interactive detached command, applying
    /// writes at most once and in `seq` order via [`StdinSequencer`]. The
    /// sequencer only advances once the process accepted the bytes, so a
    /// write that timed out before it started can be retried with the same
    /// `seq`. A write that failed or timed out after it started leaves stdin
    /// closed for good, since its effect on the process is unknown.
    pub async fn write_stdin_for_lease(
        &self,
        lease_id: &LeaseId,
        execution_id: &ExecutionId,
        seq: StdinSeq,
        data: StdinChunk,
        eof: StdinEof,
    ) -> WriteStdinResponse {
        let state = self.executions.lock().await.get(execution_id).cloned();
        let handle = match state {
            None => return WriteStdinResponse::NotFound,
            Some(state) if state.lease_id() != lease_id => return WriteStdinResponse::NotFound,
            Some(ExecutionState::Completed { .. } | ExecutionState::Running { exit: Some(_), .. }) => {
                return WriteStdinResponse::AlreadyCompleted;
            }
            Some(ExecutionState::Running { stdin: None, .. }) => {
                return WriteStdinResponse::StdinNotInteractive;
            }
            Some(ExecutionState::Running {
                stdin: Some(handle), ..
            }) => handle,
        };

        let mut sequencer = handle.sequencer.lock().await;
        if handle.is_broken() {
            return WriteStdinResponse::StdinClosed;
        }
        match sequencer.admit(seq, data, eof) {
            StdinAdmit::Duplicate => WriteStdinResponse::Duplicate {
                next_seq: sequencer.next_seq(),
            },
            StdinAdmit::Buffered => WriteStdinResponse::Buffered {
                next_seq: sequencer.next_seq(),
            },
            StdinAdmit::OutOfWindow => WriteStdinResponse::OutOfWindow {
                next_seq: sequencer.next_seq(),
            },
            StdinAdmit::Closed => WriteStdinResponse::StdinClosed,
            StdinAdmit::Apply(writes) => {
                let mut applied = 0;
                let mut failure = None;
                for write in writes {
                    match handle.apply(write).await {
                        Ok(()) => applied += 1,
                        Err(message) => {
                            failure = Some(message);
                            break;
                        }
                    }
                }
                sequencer.commit(applied);
                match failure {
                    None => WriteStdinResponse::Written {
                        next_seq: sequencer.next_seq(),
                    },
                    Some(StdinApplyError::Backpressure) => WriteStdinResponse::Backpressure {
                        next_seq: sequencer.next_seq(),
                    },
                    Some(StdinApplyError::Broken) => WriteStdinResponse::StdinClosed,
                }
            }
        }
    }

    /// Drops every execution `lease_id` owns, so a released lease leaves no
    /// state behind and a later lease cannot observe it.
    pub(super) async fn forget_executions(&self, lease_id: &LeaseId) {
        let controls = {
            let mut controls = self.controlled_executions.lock().await;
            let keys: Vec<_> = controls
                .iter()
                .filter(|(_, control)| control.owner.lease_id == *lease_id)
                .map(|(key, _)| key.clone())
                .collect();
            keys.into_iter()
                .filter_map(|key| controls.remove(&key))
                .collect::<Vec<_>>()
        };
        for control in controls {
            control.controller.close();
        }
        let forwards = self.port_forwards.lock().await.remove(lease_id.as_str());
        for forward in forwards.into_iter().flat_map(|forwards| forwards.into_values()) {
            forward.stop().await;
        }
        let tasks = {
            let mut executions = self.executions.lock().await;
            let tasks: Vec<_> = executions
                .values()
                .flat_map(|state| match state {
                    ExecutionState::Running {
                        lease_id: owner,
                        task,
                        stdin_task,
                        ..
                    } if owner == lease_id => vec![task.clone(), stdin_task.clone()],
                    _ => Vec::new(),
                })
                .flatten()
                .collect();
            executions.retain(|_, state| state.lease_id() != lease_id);
            tasks
        };
        for task in tasks {
            task.dispose().await;
        }
        self.processes.lock().await.retain(|_, meta| meta.lease_id != *lease_id);
        self.launches
            .lock()
            .await
            .retain(|_, launch| launch.lease_id != *lease_id);
    }
}

#[cfg(test)]
mod tests;
