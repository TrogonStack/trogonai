//! Which way an already-authorized command actually runs.
//!
//! The rule the routing exists to keep is that a stricter authority never
//! widens. `direct_only` means the planned pipeline or nothing, so a command
//! that no longer plans directly is refused rather than sent through a shell.
//! `shell_allowed` may go either way, and it still prefers the direct route when
//! the command plans, because the narrower route is the safer one even when the
//! wider one was permitted.
//!
//! Running the route follows the deciding, on the same settings: the route
//! settles what to run, where, and in which environment, and everything else a
//! run needs is the same whichever way the command goes, so it is described
//! once and applied to whichever run the route turns out to need.

use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, trace_log};
use trogonai_harness_permissions::command_effect::{self, Admission, ApprovalReason, DirectReadOnlyPlan, TargetOs};
use trogonai_harness_text::DIRECT_OUTPUT_LIMIT_BYTES;

use crate::command_admission::{CommandContext, CommandExecutionAuthority, ShellAuthorizationSource};
use crate::command_artifact::CommandArtifacts;
use crate::command_contract::RunCommandResult;
use crate::command_execution::{CommandRun, CommandRunError, Machine, execute_command};
use crate::direct_execution::{DirectRun, DirectRunError, RunWatcher, execute_direct_read_only};
use crate::direct_output::CallbackProjection;
use crate::direct_run::RunDeadline;
use crate::shell_execution::ShellRunError;

mod constants;
use constants::TRACE_SCOPE;

/// Which way a command was routed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteKind {
    /// The planned read-only pipeline, run without a shell.
    DirectReadOnly,
    /// A shell, on an authority that named where it came from.
    ApprovedShell,
}

/// An admitted foreground command, settled onto a route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreparedCommand {
    /// The command plans directly, and runs as the plan says.
    DirectReadOnly(DirectReadOnlyPlan),
    /// The command needs a shell, for this reason and on this authority.
    ApprovedShell {
        /// The request the route was prepared for.
        command_ctx: CommandContext,
        /// Why the direct route was not available.
        reason: ApprovalReason,
        /// Where the authority to use a shell came from.
        source: ShellAuthorizationSource,
    },
}

impl PreparedCommand {
    /// Which way this command was routed.
    #[must_use]
    pub const fn kind(&self) -> RouteKind {
        match self {
            Self::DirectReadOnly(_) => RouteKind::DirectReadOnly,
            Self::ApprovedShell { .. } => RouteKind::ApprovedShell,
        }
    }

    /// The most raw output this route's ordinary foreground result can hold.
    ///
    /// Above this the run either refuses the output or promotes it to an
    /// unordered artifact. The direct route answers with its own ceiling rather
    /// than the configured one, because a direct pipeline is not the thing the
    /// shell limit was set for.
    #[must_use]
    pub const fn foreground_result_comparison_limit(&self, approved_shell_limit: usize) -> usize {
        match self {
            Self::DirectReadOnly(_) => DIRECT_OUTPUT_LIMIT_BYTES,
            Self::ApprovedShell { .. } => approved_shell_limit,
        }
    }
}

/// Why an authorized command was not allowed onto a route after all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RouteError {
    /// The request was planned for a different operating system than this one.
    #[error("this command was planned for another operating system")]
    CommandTargetMismatch,
    /// The command no longer plans the way the authority was given for.
    #[error("this command no longer plans the way it was approved")]
    CommandAdmissionChanged,
    /// The request is not the one the shell authority was given for.
    #[error("this command is not the one the shell authority was granted for")]
    CommandAuthorityContextMismatch,
}

/// The route an authorized command takes, re-derived from the request.
///
/// # Errors
///
/// Returns [`RouteError`] when the request is not the one the authority was
/// given for, when it was planned for another machine, or when a `direct_only`
/// authority no longer covers what the command turns out to do.
pub fn prepare_authorized_route(
    tracer: &Tracer,
    command_ctx: &CommandContext,
    authority: &CommandExecutionAuthority,
    host_os: TargetOs,
) -> Result<PreparedCommand, RouteError> {
    if command_ctx.target_os != host_os {
        return Err(RouteError::CommandTargetMismatch);
    }

    match authority {
        CommandExecutionAuthority::DirectOnly(fingerprint) => {
            if !fingerprint.matches(command_ctx) {
                return Err(RouteError::CommandAdmissionChanged);
            }
            match plan_for(command_ctx) {
                Admission::DirectReadOnly(plan) => {
                    trace_log!(
                        tracer,
                        TRACE_SCOPE,
                        "shell.run authority=direct_only route=direct_read_only"
                    );
                    Ok(PreparedCommand::DirectReadOnly(plan))
                }
                Admission::ApprovalRequired(_) => Err(RouteError::CommandAdmissionChanged),
            }
        }
        CommandExecutionAuthority::ShellAllowed { fingerprint, source } => {
            if !fingerprint.matches(command_ctx) {
                return Err(RouteError::CommandAuthorityContextMismatch);
            }
            Ok(shell_route(tracer, command_ctx, *source))
        }
    }
}

fn shell_route(tracer: &Tracer, command_ctx: &CommandContext, source: ShellAuthorizationSource) -> PreparedCommand {
    let approved_shell = |reason: ApprovalReason| PreparedCommand::ApprovedShell {
        command_ctx: command_ctx.clone(),
        reason,
        source,
    };

    if command_ctx.environment.requires_shell_route() {
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "shell.run authority=shell_allowed source={} route=approved_shell environment={}",
            source.label(),
            command_ctx.environment.label()
        );
        return approved_shell(ApprovalReason::DynamicShell);
    }

    match plan_for(command_ctx) {
        Admission::DirectReadOnly(plan) => {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "shell.run authority=shell_allowed source={} route=direct_read_only",
                source.label()
            );
            PreparedCommand::DirectReadOnly(plan)
        }
        Admission::ApprovalRequired(reason) => {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "shell.run authority=shell_allowed source={} route=approved_shell reason={}",
                source.label(),
                reason.label()
            );
            approved_shell(reason)
        }
    }
}

fn plan_for(command_ctx: &CommandContext) -> Admission {
    command_effect::plan(
        &command_ctx.command,
        &command_ctx.resolved_cwd,
        command_ctx.background,
        command_ctx.target_os,
    )
}

/// What a routed command was, and what running it produced.
#[derive(Debug)]
pub struct RoutedCommandResult {
    /// Which way the command went.
    pub route: RouteKind,
    /// What running it produced.
    pub result: RunCommandResult,
}

/// Why a routed command did not produce a result.
#[derive(Debug, thiserror::Error)]
pub enum RoutedRunError {
    /// The command was not allowed onto a route.
    #[error(transparent)]
    Route(#[from] RouteError),
    /// A direct pipeline was routed onto an operating system that cannot run
    /// one.
    #[error("a direct pipeline cannot be run on this operating system")]
    UnsupportedDirectPlatform,
    /// The direct pipeline did not finish.
    #[error(transparent)]
    Direct(#[from] DirectRunError),
    /// The shell command did not finish.
    #[error(transparent)]
    Command(#[from] CommandRunError),
}

impl RoutedRunError {
    /// Whether the run ended because it outlasted the time it was given.
    ///
    /// A timeout is the one running failure a caller reports as a result rather
    /// than as an error: the command ran, and how long it ran for is what is
    /// worth saying about it.
    #[must_use]
    pub const fn is_timeout(&self) -> bool {
        matches!(
            self,
            Self::Direct(DirectRunError::TimedOut) | Self::Command(CommandRunError::Run(ShellRunError::TimedOut))
        )
    }
}

/// What a routed run is given to run with, apart from what to run.
///
/// Here the settings a route does not use are simply not passed on to it: a direct pipeline
/// keeps its own output ceiling rather than the shell one.
#[derive(Debug, Clone)]
pub struct RouteSettings<'run> {
    target_os: TargetOs,
    keep_at_most: Option<usize>,
    deadline: RunDeadline,
    cancel: CancelToken,
    force: CancelToken,
    projection: CallbackProjection,
    artifacts: Option<&'run dyn CommandArtifacts>,
}

impl<'run> RouteSettings<'run> {
    /// Settings for a run with no window and nothing to stop it.
    #[must_use]
    pub fn of(target_os: TargetOs) -> Self {
        Self {
            target_os,
            keep_at_most: None,
            deadline: RunDeadline::none(),
            cancel: CancelToken::new(),
            force: CancelToken::new(),
            projection: CallbackProjection::default(),
            artifacts: None,
        }
    }

    /// The same settings, keeping at most `bytes` of what a shell command
    /// writes.
    #[must_use]
    pub const fn keeping_at_most(mut self, bytes: usize) -> Self {
        self.keep_at_most = Some(bytes);
        self
    }

    /// The same settings, held to `deadline`.
    #[must_use]
    pub const fn within(mut self, deadline: RunDeadline) -> Self {
        self.deadline = deadline;
        self
    }

    /// The same settings, stopped as soon as `cancel` is cancelled.
    #[must_use]
    pub fn stopped_by(mut self, cancel: CancelToken) -> Self {
        self.cancel = cancel;
        self
    }

    /// The same settings, killed outright as soon as `force` is cancelled.
    ///
    /// An ordinary stop asks and waits; this is the escalation a caller reaches
    /// for once asking has already failed, and it is a second token rather than
    /// a flag on the first because a stop that escalates later must not have to
    /// be re-issued.
    #[must_use]
    pub fn killed_by(mut self, force: CancelToken) -> Self {
        self.force = force;
        self
    }

    /// The same settings, handing a watcher the bytes named by `projection`.
    #[must_use]
    pub const fn showing(mut self, projection: CallbackProjection) -> Self {
        self.projection = projection;
        self
    }

    /// The same settings, spilling output that will not fit to `artifacts`.
    #[must_use]
    pub const fn spilling_to(mut self, artifacts: &'run dyn CommandArtifacts) -> Self {
        self.artifacts = Some(artifacts);
        self
    }

    fn direct(&self, plan: &'run DirectReadOnlyPlan) -> Result<DirectRun<'run>, RoutedRunError> {
        if self.target_os == TargetOs::Other {
            return Err(RoutedRunError::UnsupportedDirectPlatform);
        }

        Ok(DirectRun::of(plan)
            .within(self.deadline)
            .stopped_by(self.cancel.clone())
            .killed_by(self.force.clone())
            .showing(self.projection))
    }

    fn shell(&self, command_ctx: &'run CommandContext) -> CommandRun<'run> {
        let mut run = CommandRun::of(
            &command_ctx.command,
            &command_ctx.resolved_cwd,
            &command_ctx.environment,
            self.target_os,
        )
        .approved_for(command_ctx.startup)
        .within(self.deadline)
        .stopped_by(self.cancel.clone())
        .killed_by(self.force.clone())
        .showing(self.projection);
        if let Some(bytes) = self.keep_at_most {
            run = run.keeping_at_most(bytes);
        }
        if let Some(artifacts) = self.artifacts {
            run = run.spilling_to(artifacts);
        }
        run
    }
}

/// Runs a command that has already been settled onto a route.
///
/// # Errors
///
/// Returns [`RoutedRunError`] when a direct pipeline was routed somewhere it
/// cannot run, or when the run itself does not finish.
pub async fn execute_prepared_command(
    route: &PreparedCommand,
    settings: &RouteSettings<'_>,
    machine: &Machine<'_>,
    tracer: &Tracer,
    watcher: &mut dyn RunWatcher,
) -> Result<RoutedCommandResult, RoutedRunError> {
    match route {
        PreparedCommand::DirectReadOnly(plan) => {
            let run = settings.direct(plan)?;
            let result = execute_direct_read_only(&run, machine.spawn, machine.clock, watcher).await?;
            Ok(RoutedCommandResult {
                route: RouteKind::DirectReadOnly,
                result,
            })
        }
        PreparedCommand::ApprovedShell { command_ctx, .. } => {
            let run = settings.shell(command_ctx);
            let result = execute_command(&run, machine, tracer, watcher).await?;
            Ok(RoutedCommandResult {
                route: RouteKind::ApprovedShell,
                result,
            })
        }
    }
}

/// Settles an authorized command onto a route and runs it there.
///
/// # Errors
///
/// Returns [`RoutedRunError`] when the settings and the request disagree about
/// where this runs, when the authority no longer covers what the command does,
/// or when the run itself does not finish.
pub async fn execute_planned_command(
    command_ctx: &CommandContext,
    authority: &CommandExecutionAuthority,
    settings: &RouteSettings<'_>,
    machine: &Machine<'_>,
    tracer: &Tracer,
    watcher: &mut dyn RunWatcher,
) -> Result<RoutedCommandResult, RoutedRunError> {
    validate_config_context(command_ctx, settings.target_os)?;
    let route = prepare_authorized_route(tracer, command_ctx, authority, settings.target_os)?;
    execute_prepared_command(&route, settings, machine, tracer, watcher).await
}

/// Checks that the configuration and the request agree about where this runs.
///
/// # Errors
///
/// Returns [`RouteError`] when the request was planned for another operating
/// system.
pub fn validate_config_context(command_ctx: &CommandContext, host_os: TargetOs) -> Result<(), RouteError> {
    if command_ctx.target_os != host_os {
        return Err(RouteError::CommandTargetMismatch);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
