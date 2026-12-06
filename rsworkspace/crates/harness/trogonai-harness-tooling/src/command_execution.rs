//! Running one authorized command on this machine.
//!
//! A command either arrives as a line for a login shell to read, or as an
//! explicit shell invocation the environment named. Both end as one child
//! process, an exit status and two strings.

use std::path::Path;

use trogonai_harness_contracts::{CommandEnvironment, ShellProfile};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, PipelineSpawn, trace_log};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::shell_invocation::{Invocation, InvocationError, captured_invocation};
use trogonai_harness_permissions::shell_snapshot::ReplayLaunch;

use crate::command_artifact::CommandArtifacts;
use crate::command_contract::{CommandStatus, RunCommandResult, format_output_with_status};
use crate::direct_execution::RunWatcher;
use crate::direct_output::CallbackProjection;
use crate::direct_run::{RunControl, RunDeadline, TerminationCause, now_ms};
use crate::shell_execution::{SCRIPT_FROM_STDIN_LAUNCHER, ShellInput, ShellRun, ShellRunError, execute_shell};
use crate::shell_snapshot::{
    AcquireError, Acquired, ApprovalEpoch, Lease, ShellSnapshots, StartupApproval, WaitControl,
};
use crate::snapshot_replay::ReplaySpawn;

mod constants;
use constants::{APPROVAL_RESET_MESSAGE, APPROVAL_RESET_STATUS, TRACE_SCOPE};

/// Why a command produced no result at all.
#[derive(Debug, thiserror::Error)]
pub enum CommandRunError {
    /// The command asked to run somewhere no command can be started.
    #[error("this command environment is not one a command can be started in")]
    InvalidCommandEnvironment,
    /// The environment names a shell that cannot be started.
    #[error("the command environment names a shell that cannot be started: {0}")]
    UnusableShell(#[from] InvocationError),
    /// The run itself had nothing to report.
    #[error(transparent)]
    Run(#[from] ShellRunError),
}

/// What a command is run with.
///
/// Keeping them apart is what makes a caller state, once, what this machine can do, and then
/// describe as many commands as it likes against it.
pub struct Machine<'a> {
    /// Starts a child process and reports what it writes.
    pub spawn: &'a dyn PipelineSpawn,
    /// Reads the wall clock a deadline is measured against.
    pub clock: &'a dyn Clock,
    /// The captured login shell user-profile commands start from, when this
    /// machine keeps one.
    pub snapshots: Option<&'a ShellSnapshots>,
}

/// One command, and everything about how it is meant to run.
#[derive(Debug, Clone)]
pub struct CommandRun<'run> {
    command: &'run str,
    cwd: &'run str,
    environment: &'run CommandEnvironment,
    target_os: TargetOs,
    keep_at_most: usize,
    deadline: RunDeadline,
    cancel: CancelToken,
    force: CancelToken,
    projection: CallbackProjection,
    artifacts: Option<&'run dyn CommandArtifacts>,
    startup: StartupApproval,
}

impl<'run> CommandRun<'run> {
    /// A run of `command` in `cwd` on `target_os`, in the environment it was
    /// authorized under.
    #[must_use]
    pub fn of(command: &'run str, cwd: &'run str, environment: &'run CommandEnvironment, target_os: TargetOs) -> Self {
        Self {
            command,
            cwd,
            environment,
            target_os,
            keep_at_most: usize::MAX,
            deadline: RunDeadline::none(),
            cancel: CancelToken::new(),
            force: CancelToken::new(),
            projection: CallbackProjection::default(),
            artifacts: None,
            startup: StartupApproval::Unbound,
        }
    }

    /// The same run, approved against the startup files as `startup` says.
    #[must_use]
    pub const fn approved_for(mut self, startup: StartupApproval) -> Self {
        self.startup = startup;
        self
    }

    /// The same run, carrying at most `bytes` of what the command writes.
    #[must_use]
    pub const fn keeping_at_most(mut self, bytes: usize) -> Self {
        self.keep_at_most = bytes;
        self
    }

    /// The same run, held to `deadline`.
    #[must_use]
    pub const fn within(mut self, deadline: RunDeadline) -> Self {
        self.deadline = deadline;
        self
    }

    /// The same run, killed outright as soon as `force` is cancelled.
    #[must_use]
    pub fn killed_by(mut self, force: CancelToken) -> Self {
        self.force = force;
        self
    }

    /// The same run, stopped as soon as `cancel` is cancelled.
    #[must_use]
    pub fn stopped_by(mut self, cancel: CancelToken) -> Self {
        self.cancel = cancel;
        self
    }

    /// The same run, handing a watcher the bytes named by `projection`.
    #[must_use]
    pub const fn showing(mut self, projection: CallbackProjection) -> Self {
        self.projection = projection;
        self
    }

    /// The same run, putting output past the allowance into `artifacts`.
    #[must_use]
    pub const fn spilling_to(mut self, artifacts: &'run dyn CommandArtifacts) -> Self {
        self.artifacts = Some(artifacts);
        self
    }

    /// What the run's own controls say as of `now_ms`.
    fn control(&self, now_ms: i64) -> RunControl {
        RunControl {
            cancelled: self.cancel.is_cancelled(),
            deadline_expired: self.deadline.expired_at(now_ms),
        }
    }

    /// This run as the shell run of `argv`, reading `input`.
    fn shell(&self, argv: &'run [String], input: ShellInput<'run>) -> ShellRun<'run> {
        let run = ShellRun::of(self.command, self.cwd, argv)
            .reading(input)
            .keeping_at_most(self.keep_at_most)
            .within(self.deadline)
            .stopped_by(self.cancel.clone())
            .killed_by(self.force.clone())
            .showing(self.projection);
        match self.artifacts {
            Some(artifacts) => run.spilling_to(artifacts),
            None => run,
        }
    }
}

/// Runs `run` and reports what it did, or why it did not run at all.
///
/// # Errors
///
/// Returns [`CommandRunError`] when the command names an environment nothing
/// can be started in, when the shell that environment names cannot be started,
/// or when the run itself finished with nothing to report.
pub async fn execute_command(
    run: &CommandRun<'_>,
    machine: &Machine<'_>,
    tracer: &Tracer,
    watcher: &mut dyn RunWatcher,
) -> Result<RunCommandResult, CommandRunError> {
    if let Some(interruption) = run.control(now_ms(machine.clock)).interruption() {
        return Err(refused(interruption).into());
    }

    let invocation = match run.environment {
        CommandEnvironment::Legacy => None,
        CommandEnvironment::WorkspaceClean => {
            return Err(CommandRunError::InvalidCommandEnvironment);
        }
        CommandEnvironment::Shell { profile, path } => {
            if let (ShellProfile::User, Some(owner)) = (profile, machine.snapshots)
                && let Some(result) = from_snapshot(run, path, owner, machine, tracer, watcher).await?
            {
                return Ok(result);
            }
            Some(explicit(run, tracer)?)
        }
    };
    local(run, invocation.as_ref(), machine, watcher).await
}

/// The shell invocation the environment names, starting the shell the way it
/// always has.
fn explicit(run: &CommandRun<'_>, tracer: &Tracer) -> Result<Invocation, CommandRunError> {
    let invocation = captured_invocation(run.environment, run.command, run.target_os)?;
    trace_log!(
        tracer,
        TRACE_SCOPE,
        "explicit command environment={} shell={}",
        run.environment.label(),
        invocation.path().display()
    );
    Ok(invocation)
}

/// Runs a user-profile command in a clean shell that replays the captured
/// login shell, or says it has to read its startup files itself.
///
/// Nothing comes back when there is no snapshot to use, or when the replayed shell provably
/// never reached the command, and in both cases the command has not run.
async fn from_snapshot(
    run: &CommandRun<'_>,
    shell: &Path,
    owner: &ShellSnapshots,
    machine: &Machine<'_>,
    tracer: &Tracer,
    watcher: &mut dyn RunWatcher,
) -> Result<Option<RunCommandResult>, CommandRunError> {
    let wait = WaitControl {
        cancel: &run.cancel,
        deadline: run.deadline,
        clock: machine.clock,
    };
    let acquired = owner.acquire(shell, run.cwd, wait).await.map_err(|error| match error {
        AcquireError::Cancelled => ShellRunError::Cancelled,
        AcquireError::TimedOut => ShellRunError::TimedOut,
    })?;
    let lease = match acquired {
        Acquired::Snapshot(lease) => lease,
        Acquired::FullStartup => {
            return Ok(stale(run, owner.approval_epoch()).then(|| approval_reset(run, tracer)));
        }
    };
    if stale(run, lease.generation().epoch()) {
        return Ok(Some(approval_reset(run, tracer)));
    }
    let Ok(launch) = ReplayLaunch::new(
        lease.generation().shell(),
        lease.generation().state(),
        run.command,
        owner.start_marker(),
    ) else {
        return Ok(None);
    };
    trace_log!(
        tracer,
        TRACE_SCOPE,
        "command runner snapshot generation={} shell={} replay_bytes={}",
        lease.generation().id().get(),
        lease.generation().shell().display(),
        lease.generation().state().replay().len()
    );
    let spawn = ReplaySpawn::new(
        machine.spawn,
        lease.generation().state().environment().variables(),
        launch.start(),
    );
    let argv = launch.argv().to_vec();
    let outcome = execute_shell(
        &run.shell(&argv, ShellInput::Script(launch.script())),
        &spawn,
        machine.clock,
        watcher,
    )
    .await;
    if spawn.command_started() || run.control(now_ms(machine.clock)).interruption().is_some() {
        return Ok(Some(outcome?));
    }
    match outcome {
        Ok(_) | Err(ShellRunError::OutputFailure(_) | ShellRunError::ExecutableUnavailable(_)) => {
            replay_failed(owner, &lease, tracer);
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

fn replay_failed(owner: &ShellSnapshots, lease: &Lease, tracer: &Tracer) {
    trace_log!(
        tracer,
        TRACE_SCOPE,
        "command runner snapshot replay failed generation={}; rerunning with full startup",
        lease.generation().id().get()
    );
    owner.mark_replay_failed(lease);
}

/// Whether `run` was approved against startup files other than `current`.
fn stale(run: &CommandRun<'_>, current: ApprovalEpoch) -> bool {
    matches!(run.startup, StartupApproval::Epoch(approved) if approved != current)
}

/// The result for a command whose approval predates a change to the startup
/// files. Nothing ran; asking for the command again asks for approval again.
fn approval_reset(run: &CommandRun<'_>, tracer: &Tracer) -> RunCommandResult {
    trace_log!(tracer, TRACE_SCOPE, "command runner rejected stale shell approval");
    format_output_with_status(
        run.command,
        run.cwd,
        CommandStatus::ExitCode(APPROVAL_RESET_STATUS),
        "",
        APPROVAL_RESET_MESSAGE,
        None,
        false,
    )
}

/// The command run on this machine with nothing wrapped around it.
async fn local(
    run: &CommandRun<'_>,
    invocation: Option<&Invocation>,
    machine: &Machine<'_>,
    watcher: &mut dyn RunWatcher,
) -> Result<RunCommandResult, CommandRunError> {
    match invocation {
        Some(invocation) => {
            let argv = invocation.argv().to_vec();
            Ok(execute_shell(
                &run.shell(&argv, ShellInput::Closed),
                machine.spawn,
                machine.clock,
                watcher,
            )
            .await?)
        }
        None => raw_shell(run, run.command, machine, watcher).await,
    }
}

/// `script` handed to a login shell on the shell's own standard input.
async fn raw_shell(
    run: &CommandRun<'_>,
    script: &str,
    machine: &Machine<'_>,
    watcher: &mut dyn RunWatcher,
) -> Result<RunCommandResult, CommandRunError> {
    let argv = launcher_argv();
    Ok(execute_shell(
        &run.shell(&argv, ShellInput::Script(script)),
        machine.spawn,
        machine.clock,
        watcher,
    )
    .await?)
}

/// The shell that reads its command off its own standard input.
fn launcher_argv() -> Vec<String> {
    vec!["sh".to_owned(), "-lc".to_owned(), SCRIPT_FROM_STDIN_LAUNCHER.to_owned()]
}

/// The refusal a run that was over before it started is reported as.
const fn refused(cause: TerminationCause) -> ShellRunError {
    match cause {
        TerminationCause::TimedOut => ShellRunError::TimedOut,
        TerminationCause::Cancelled | TerminationCause::OutputLimit | TerminationCause::OutputFailure => {
            ShellRunError::Cancelled
        }
    }
}

#[cfg(test)]
mod tests;
