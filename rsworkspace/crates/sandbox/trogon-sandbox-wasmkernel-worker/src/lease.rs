use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_nats::jetstream;
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{
    CommandLaunchOrigin, CommandOutput, ExecutionId, KillCommandResponse, LeaseAttemptIdentity, LeaseError,
    PollCommandResponse, RunCommandRequest, RunCommandResponse, RunCommandStartedResponse, StopCommandResponse,
    StopSignal, TenantId, UnixSignal,
};
use trogon_sandbox_protocol::VerbScope;
use trogon_sandbox_wasmkernel_protocol::{Command, Env, Exited, GuestPath, RunRequest, TimeLimit, Who};

use crate::admitted_spec::AdmittedSpec;
use crate::commands::{CommandError, CommandLaunch, Executions, OutputPublisher, RunOutput, RunningCommand, exit_code};
use crate::constants::{
    FILE_REQUESTS, KILL_LIMIT, REPLY_GRACE, SCRIPT_LIMIT, SIGNAL_REQUESTS, SIGNAL_SCRIPT, WORKING_DIR_SCRIPT,
};
use crate::host::{HostError, HostProcess, HostRun, OutputSink};
use crate::script_output::ScriptOutput;
use crate::who::name_of;

/// One lease of this worker, from its dispatch to its cleanup.
pub(crate) struct Lease {
    pub(crate) identity: LeaseAttemptIdentity,
    pub(crate) tenant: TenantId,
    pub(crate) spec: AdmittedSpec,
    /// Cancelled when the lease ends. This also ends its host.
    pub(crate) closing: CancellationToken,
    host: OnceLock<HostProcess>,
    executions: Executions,
    /// How many commands may run at once.
    max_commands: usize,
    commands: Arc<Semaphore>,
    files: Semaphore,
    signals: Semaphore,
}

impl Lease {
    /// `max_running` is what the host runs at once, commands and the worker's own scripts together.
    pub(crate) fn new(
        identity: LeaseAttemptIdentity,
        tenant: TenantId,
        spec: AdmittedSpec,
        closing: CancellationToken,
        max_running: u32,
    ) -> Self {
        let max_commands = (max_running as usize).saturating_sub(FILE_REQUESTS + SIGNAL_REQUESTS);
        Self {
            identity,
            tenant,
            spec,
            closing,
            host: OnceLock::new(),
            executions: Executions::default(),
            max_commands,
            commands: Arc::new(Semaphore::new(max_commands)),
            files: Semaphore::new(FILE_REQUESTS),
            signals: Semaphore::new(SIGNAL_REQUESTS),
        }
    }

    /// Gives the lease its running host.
    pub(crate) fn serve(&self, host: HostProcess) {
        let _ = self.host.set(host);
    }

    /// Makes the folder the lease's commands start in. False when the guest cannot.
    pub(crate) async fn make_working_dir(&self) -> Result<bool, CommandError> {
        let Some(dir) = &self.spec.working_dir else {
            return Ok(true);
        };
        let args = [dir.as_str(), name_of(self.spec.who)];
        let made = self.script(WORKING_DIR_SCRIPT, &args, Vec::new(), Who::Root, 0).await?;
        Ok(made.exit_code == 0)
    }

    /// Whether a signed request names exactly this assignment. Every part counts: another tenant, worker, attempt or
    /// epoch with the same lease id is another lease.
    pub(crate) fn is_named_by(&self, scope: &VerbScope) -> bool {
        let target = &self.identity.target;
        scope.tenant == self.tenant
            && scope.lease_id == self.identity.lease_id
            && scope.worker_id.as_ref() == Some(&target.worker_id)
            && scope.attempt_id.as_ref() == Some(&target.attempt_id)
            && scope.epoch == target.epoch
    }

    /// Whether the lease takes requests.
    pub(crate) fn is_open(&self) -> bool {
        self.host.get().is_some() && !self.closing.is_cancelled()
    }

    /// Ends the lease's host and returns once it is gone.
    pub(crate) async fn close(&self) -> Result<(), HostError> {
        self.closing.cancel();
        match self.host.get() {
            Some(host) => host.retire().await,
            None => Ok(()),
        }
    }

    /// Waits for the lease's turn to work on files. Held from before the request is received, this bounds what the
    /// worker and the host keep in memory for the lease.
    pub(crate) async fn file_turn(&self) -> Option<SemaphorePermit<'_>> {
        self.files.acquire().await.ok()
    }

    pub(crate) async fn run(
        self: &Arc<Self>,
        request: &RunCommandRequest,
        jetstream: &jetstream::Context,
    ) -> RunCommandResponse {
        match self.launch(request, jetstream).await {
            Ok(response) => response,
            Err(error) => RunCommandResponse::Denied(error.denial()),
        }
    }

    async fn launch(
        self: &Arc<Self>,
        request: &RunCommandRequest,
        jetstream: &jetstream::Context,
    ) -> Result<RunCommandResponse, CommandError> {
        let host = self.host()?;
        let launch = CommandLaunch::parse(request, &self.spec, host.capacities())?;
        let limit = self.max_commands;
        let place = self
            .commands
            .clone()
            .try_acquire_owned()
            .map_err(|_| CommandError::Concurrency { limit })?;
        let (detached, execution_id) = (launch.detached, launch.execution_id.clone());
        let deadline = Instant::now() + launch.time_limit() + REPLY_GRACE;
        let publisher = request
            .stream_output
            .is_enabled()
            .then(|| OutputPublisher::new(jetstream.clone(), request.lease_id.clone(), execution_id.clone()));
        let output = RunOutput::new(request, publisher);
        let mut run = host.link().run(|id| launch.request(id), Vec::new(), output).await?;
        if !detached {
            return Ok(RunCommandResponse::Completed(self.finish(&mut run, deadline).await?));
        }
        // The host names the process or says at once why there is none.
        let Some(pid) = self.within(deadline, run.started()).await? else {
            return Ok(RunCommandResponse::Completed(self.finish(&mut run, deadline).await?));
        };
        let command = RunningCommand {
            request: run.id(),
            pid,
            ended: CancellationToken::new(),
        };
        self.executions.start(execution_id.clone(), command);
        let (lease, id) = (self.clone(), execution_id.clone());
        tokio::spawn(async move {
            let result = lease.finish(&mut run, deadline).await.map_err(CommandError::denial);
            // Whoever polls the result may start the next command right away.
            drop(place);
            lease.executions.finish(&id, result);
        });
        Ok(RunCommandResponse::Started(RunCommandStartedResponse {
            execution_id,
            origin: CommandLaunchOrigin::Created,
        }))
    }

    async fn finish(&self, run: &mut HostRun<RunOutput>, deadline: Instant) -> Result<CommandOutput, CommandError> {
        let (output, ended) = self.ended(run, deadline).await?;
        let exit = ended.as_ref().ok().map(|exited| exited.exit);
        let reply = output.finish(exit).await;
        ended.map_err(|error| CommandError::from_host(error, self.max_commands))?;
        reply.ok_or(CommandError::Host(HostError::Gone))
    }

    /// Waits for a run's end, and gives the host up when it does not report it in time.
    async fn ended<S: OutputSink>(
        &self,
        run: &mut HostRun<S>,
        deadline: Instant,
    ) -> Result<(S, Result<Exited, HostError>), HostError> {
        self.within(deadline, run.ended()).await?
    }

    async fn within<T>(&self, deadline: Instant, answer: impl Future<Output = T>) -> Result<T, HostError> {
        match tokio::time::timeout_at(deadline, answer).await {
            Ok(answer) => Ok(answer),
            Err(_) => {
                tracing::error!(lease_id = %self.identity.lease_id, "a wasmkernel host does not report a command's end");
                self.host()?.give_up();
                Err(HostError::Gone)
            }
        }
    }

    pub(crate) fn poll_command(&self, id: &ExecutionId) -> PollCommandResponse {
        self.executions.poll(id)
    }

    pub(crate) async fn kill_command(&self, id: &ExecutionId, signal: UnixSignal) -> KillCommandResponse {
        let command = match self.executions.running(id) {
            None => return KillCommandResponse::NotFound,
            Some(None) => return KillCommandResponse::AlreadyCompleted,
            Some(Some(command)) => command,
        };
        match self.signal(&command, signal).await {
            Ok(true) => KillCommandResponse::Signaled,
            Ok(false) => KillCommandResponse::AlreadyCompleted,
            Err(error) => KillCommandResponse::Denied(error.denial()),
        }
    }

    /// Asks a command to end and kills it when it has not after `grace`.
    pub(crate) async fn stop_command(&self, id: &ExecutionId, grace: Duration) -> StopCommandResponse {
        let command = match self.executions.running(id) {
            None => return StopCommandResponse::NotFound,
            Some(None) => return StopCommandResponse::AlreadyCompleted,
            Some(Some(command)) => command,
        };
        for (signal, wait) in [(StopSignal::Term, grace), (StopSignal::Kill, KILL_LIMIT)] {
            let sent = match signal {
                StopSignal::Term => UnixSignal::Term,
                StopSignal::Kill => UnixSignal::Kill,
            };
            match self.signal(&command, sent).await {
                Ok(true) => {}
                Ok(false) => return StopCommandResponse::AlreadyCompleted,
                Err(error) => return StopCommandResponse::Denied(error.denial()),
            }
            if tokio::time::timeout(wait, command.ended.cancelled()).await.is_ok() {
                return StopCommandResponse::Stopped { signal };
            }
        }
        StopCommandResponse::Denied(LeaseError::Backend {
            message: "the command was killed but its end was not reported".into(),
        })
    }

    /// Signals the command's process group, as wasmkernel does when it kills one. False when it ended first.
    async fn signal(&self, command: &RunningCommand, signal: UnixSignal) -> Result<bool, CommandError> {
        if command.ended.is_cancelled() {
            return Ok(false);
        }
        if signal == UnixSignal::Kill {
            self.host()?.link().kill(command.request).await?;
            return Ok(true);
        }
        let (name, group) = (signal.as_str(), format!("-{}", command.pid));
        let _turn = self.signals.acquire().await.map_err(|_| HostError::Gone)?;
        let sent = self
            .script(SIGNAL_SCRIPT, &[name, &group], Vec::new(), Who::Root, 0)
            .await?;
        if sent.exit_code == 0 {
            return Ok(true);
        }
        // No process of the group is left, so the end is on its way.
        match tokio::time::timeout(KILL_LIMIT, command.ended.cancelled()).await {
            Ok(()) => Ok(false),
            Err(_) => Err(CommandError::Refused(
                "the command's process group took no signal".into(),
            )),
        }
    }

    /// Runs a script of the worker's own as `who`, with `args` as its `$1`, `$2` and so on. The caller holds a turn.
    pub(crate) async fn script(
        &self,
        script: &str,
        args: &[&str],
        stdin: Vec<u8>,
        who: Who,
        max_stdout_bytes: usize,
    ) -> Result<ScriptOutput, CommandError> {
        let command = Command::new(["sh", "-c", script, "sh"].into_iter().chain(args.iter().copied()))?;
        let (cwd, limit) = (GuestPath::new("/")?, TimeLimit::new(SCRIPT_LIMIT)?);
        let request = |id| RunRequest {
            id,
            command,
            cwd: Some(cwd),
            env: Env::default(),
            who,
            time_limit_ms: limit,
            max_output_bytes: None,
        };
        let deadline = Instant::now() + SCRIPT_LIMIT + REPLY_GRACE;
        let output = ScriptOutput::new(max_stdout_bytes);
        let mut run = self.host()?.link().run(request, stdin, output).await?;
        let (mut output, ended) = self.ended(&mut run, deadline).await?;
        let exited = ended.map_err(|error| CommandError::from_host(error, self.max_commands))?;
        output.exit_code = exit_code(exited.exit);
        Ok(output)
    }

    fn host(&self) -> Result<&HostProcess, HostError> {
        self.host.get().ok_or(HostError::Gone)
    }
}

#[cfg(test)]
mod tests;
