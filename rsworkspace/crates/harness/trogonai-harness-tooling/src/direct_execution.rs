//! Running a command that has no terminal, and making a result of what it did.
//!
//! What is left is the part that is actually about a direct command: how much
//! of the output the run may keep, what the bytes are projected to before a
//! model sees them, who is shown the run while it is still running, and which
//! of several racing reasons a run that stopped early stopped for.

use std::collections::BTreeMap;

use futures_util::StreamExt;

use trogonai_harness_host::{
    AgentIdentity, CancelToken, Clock, Command, Pipeline, PipelineEvent, PipelineSpawn, PipelineStream, ProcessError,
};
use trogonai_harness_permissions::command_effect::{
    DirectReadOnlyPlan, EnvironmentProfile, MAX_DIRECT_PIPELINE_STAGES,
};
use trogonai_harness_text::{Charge, CommandOutputProjector, DIRECT_OUTPUT_LIMIT_BYTES, OutputBudget};
use trogonai_harness_workspace::{RepositoryFilters, SafeGitRefusalError};

use crate::command_contract::RunCommandResult;
use crate::command_output::Stream;
use crate::direct_output::{CallbackProjection, Delivery, DirectOutput};
use crate::direct_run::{
    DirectRunReport, RunControl, RunDeadline, Termination, TerminationCause, direct_result, elapsed_ms,
    environment_for_profile, now_ms,
};

mod constants;
use constants::FILTER_LISTING_LIMIT_BYTES;

/// Why a direct run has no result to report.
#[derive(Debug, thiserror::Error)]
pub enum DirectRunError {
    /// The plan had no stages, or more than a pipeline may have.
    #[error("a direct plan runs between one and {MAX_DIRECT_PIPELINE_STAGES} stages")]
    InvalidPlan,
    /// A stage named a program this machine does not have.
    #[error("the program {0} is not on this machine")]
    ExecutableUnavailable(String),
    /// The person asked for the run to stop.
    #[error("the command was stopped")]
    Cancelled,
    /// The run outlasted the time it was given.
    #[error("the command outlasted the time it was given")]
    TimedOut,
    /// The command wrote more than the run was allowed to keep.
    #[error("the command wrote more than the {0} bytes this run may keep")]
    OutputLimit(usize),
    /// A stage could not be started, or could not be read.
    #[error("the command could not be run: {0}")]
    OutputFailure(String),
    /// A git stage could not be run with the repository's programs off, so it
    /// was not run at all.
    #[error("{}", .0.hold_message())]
    UnsafeGit(SafeGitRefusalError),
}

/// Somebody being shown a direct run while it is still running.
///
/// Here a read answers with what it produced and this is who it is handed to; a caller watching
/// nothing uses [`Unwatched`] and pays for nothing.
///
/// Taking a read is asynchronous because a watcher that files the bytes
/// somewhere durable files them as they arrive: holding a whole command's
/// output in memory until the command ends is exactly what a watcher that
/// spills is there to avoid.
#[async_trait::async_trait]
pub trait RunWatcher: Send {
    /// Takes what one read of the running command produced.
    async fn saw(&mut self, delivery: Delivery);
}

/// A watcher for a caller that is not watching.
#[derive(Debug, Clone, Copy, Default)]
pub struct Unwatched;

#[async_trait::async_trait]
impl RunWatcher for Unwatched {
    async fn saw(&mut self, _delivery: Delivery) {}
}

/// What one direct run is given to run with.
#[derive(Debug, Clone)]
pub struct DirectRun<'run> {
    plan: &'run DirectReadOnlyPlan,
    limit: usize,
    deadline: RunDeadline,
    cancel: CancelToken,
    force: CancelToken,
    projection: CallbackProjection,
}

impl<'run> DirectRun<'run> {
    /// A run of `plan` with the usual allowance, no window, and nothing to stop
    /// it.
    #[must_use]
    pub fn of(plan: &'run DirectReadOnlyPlan) -> Self {
        Self {
            plan,
            limit: DIRECT_OUTPUT_LIMIT_BYTES,
            deadline: RunDeadline::none(),
            cancel: CancelToken::new(),
            force: CancelToken::new(),
            projection: CallbackProjection::default(),
        }
    }

    /// The same run, keeping at most `bytes` of what the command writes.
    #[must_use]
    pub const fn keeping_at_most(mut self, bytes: usize) -> Self {
        self.limit = bytes;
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

    /// What the run's own controls say as of `now_ms`.
    fn control(&self, now_ms: i64) -> RunControl {
        RunControl {
            cancelled: self.cancel.is_cancelled(),
            deadline_expired: self.deadline.expired_at(now_ms),
        }
    }

    /// Every stage as a command, with its environment replaced.
    fn stages(&self) -> Result<Vec<Command>, DirectRunError> {
        if self.plan.stages.is_empty() || self.plan.stages.len() > MAX_DIRECT_PIPELINE_STAGES {
            return Err(DirectRunError::InvalidPlan);
        }

        let mut stages = Vec::with_capacity(self.plan.stages.len());
        for stage in &self.plan.stages {
            let mut argv = stage.argv.clone().into_iter();
            let Some(program) = argv.next() else {
                return Err(DirectRunError::InvalidPlan);
            };
            let environment = environment_for_profile(stage.environment_profile)
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect::<BTreeMap<_, _>>();
            let mut command = Command::new(program).with_only(environment);
            AgentIdentity::TROGONAI.announce_to(&mut command);
            command.args = argv.collect();
            command.cwd = Some(self.plan.cwd.clone().into());
            stages.push(command);
        }
        Ok(stages)
    }
}

/// Runs `run`'s plan and reports what it did, or why it did not finish.
///
/// The run stops for exactly one reason and the reason is decided once. A
/// reader that hit the output limit and a reader whose stage died both have
/// something to report, but a person who asked for a stop or a window that
/// closed is the reason whichever reader noticed first, because a broken pipe
/// is a consequence of the stop rather than its cause.
///
/// # Errors
///
/// Returns [`DirectRunError`] when the plan cannot run, when it stops early, or
/// when it writes more than the run may keep.
pub async fn execute_direct_read_only(
    run: &DirectRun<'_>,
    spawn: &dyn PipelineSpawn,
    clock: &dyn Clock,
    watcher: &mut dyn RunWatcher,
) -> Result<RunCommandResult, DirectRunError> {
    let stages = run.stages()?;
    let started_ms = now_ms(clock);
    if let Some(interruption) = run.control(started_ms).interruption() {
        return Err(refusal(interruption, run.limit, String::new()));
    }
    let stages = with_repository_programs_off(run, spawn, stages, started_ms).await?;

    let mut pipeline = Pipeline::of(stages)
        .stopped_by(run.cancel.clone())
        .killed_by(run.force.clone());
    if let Some(window) = run.deadline.left_at(started_ms) {
        pipeline = pipeline.within(window);
    }
    let mut events = spawn.start(pipeline).await.map_err(failed_to_start)?;

    let mut output = DirectOutput::new(run.projection);
    let mut budget = OutputBudget::new(run.limit);
    let mut projectors: BTreeMap<(usize, PipelineStream), CommandOutputProjector> = BTreeMap::new();
    let mut termination = Termination::running();
    let mut reported = String::new();
    let mut status = None;

    while let Some(event) = events.next().await {
        let event = match event {
            Ok(event) => event,
            Err(error) => {
                reported = error.to_string();
                termination.commit(cause_of(&error), run.control(now_ms(clock)));
                break;
            }
        };
        match event {
            PipelineEvent::Ended { status: ended, .. } => status = Some(ended),
            PipelineEvent::Wrote { stage, stream, bytes } => {
                match budget.charge(bytes.len()) {
                    Charge::Admitted => {}
                    Charge::Tripped => {
                        termination.commit(TerminationCause::OutputLimit, run.control(now_ms(clock)));
                        break;
                    }
                    Charge::Refused => break,
                }
                let projector = projectors.entry((stage, stream)).or_default();
                let mut projected = String::new();
                projector.push(&bytes, &mut projected);
                watcher.saw(output.append(watched(stream), &bytes, &projected)).await;
            }
        }
    }
    // A caller that has stopped reading has stopped the run.
    drop(events);

    let stopping = termination.is_stopping();
    for ((_, stream), mut projector) in projectors {
        if !stopping {
            let mut tail = String::new();
            projector.finish(&mut tail);
            watcher.saw(output.append(watched(stream), &[], &tail)).await;
        }
        output.add_projection_stats(projector.escaped_controls(), projector.escaped_invalid());
    }

    if let Some(cause) = termination.cause() {
        // A run whose window closed is still shown what it managed to say, so a
        // watcher's last line is not lost to the timeout that followed it.
        if cause == TerminationCause::TimedOut {
            deliver_pending(&mut output, watcher).await;
        }
        return Err(refusal(cause, run.limit, reported));
    }
    deliver_pending(&mut output, watcher).await;

    let Some(status) = status else {
        return Err(DirectRunError::OutputFailure(
            "the pipeline never said how it ended".to_owned(),
        ));
    };
    Ok(direct_result(
        run.plan,
        &DirectRunReport {
            status,
            stdout: output.stdout().to_owned(),
            stderr: output.stderr().to_owned(),
            stdout_bytes: output.stdout_bytes(),
            stderr_bytes: output.stderr_bytes(),
            duration_ms: elapsed_ms(started_ms, now_ms(clock)),
        },
    ))
}

/// The same stages, with every git stage told to run none of the filter drivers
/// the repository defines.
///
/// The drivers are listed by the first git stage's own program, environment
/// and directory, so the list is of exactly the config that stage would read.
async fn with_repository_programs_off(
    run: &DirectRun<'_>,
    spawn: &dyn PipelineSpawn,
    mut stages: Vec<Command>,
    started_ms: i64,
) -> Result<Vec<Command>, DirectRunError> {
    let git_stages: Vec<usize> = run
        .plan
        .stages
        .iter()
        .enumerate()
        .filter(|(_, stage)| stage.environment_profile == EnvironmentProfile::GitReadOnly)
        .map(|(index, _)| index)
        .collect();
    let Some(&first) = git_stages.first() else {
        return Ok(stages);
    };

    let mut query = stages[first].clone();
    query.args = RepositoryFilters::query_arguments();
    let mut pipeline = Pipeline::of(vec![query])
        .stopped_by(run.cancel.clone())
        .killed_by(run.force.clone());
    if let Some(window) = run.deadline.left_at(started_ms) {
        pipeline = pipeline.within(window);
    }
    let mut events = spawn.start(pipeline).await.map_err(failed_to_start)?;
    let unreadable = || DirectRunError::UnsafeGit(SafeGitRefusalError::ConfigUnreadable);
    let mut listing = Vec::new();
    let mut status = None;
    while let Some(event) = events.next().await {
        match event {
            Err(ProcessError::Cancelled) => return Err(DirectRunError::Cancelled),
            Err(ProcessError::Timeout(_)) => return Err(DirectRunError::TimedOut),
            Err(_) if run.cancel.is_cancelled() => return Err(DirectRunError::Cancelled),
            Err(_) => return Err(unreadable()),
            Ok(PipelineEvent::Wrote {
                stream: PipelineStream::Stdout,
                bytes,
                ..
            }) => {
                listing.extend_from_slice(&bytes);
                if listing.len() > FILTER_LISTING_LIMIT_BYTES {
                    return Err(unreadable());
                }
            }
            Ok(PipelineEvent::Wrote { .. }) => {}
            Ok(PipelineEvent::Ended { status: ended, .. }) => status = Some(ended),
        }
    }
    drop(events);

    let status = status.ok_or_else(unreadable)?;
    let overrides = RepositoryFilters::from_listing(status, &listing)
        .map_err(DirectRunError::UnsafeGit)?
        .overrides();
    for index in git_stages {
        stages[index].args.splice(0..0, overrides.iter().cloned());
    }
    Ok(stages)
}

/// Hands over whatever either stream is still holding, complete line or not.
async fn deliver_pending(output: &mut DirectOutput, watcher: &mut dyn RunWatcher) {
    let watched = output.finish();
    if !watched.is_empty() {
        watcher
            .saw(Delivery {
                accepted: None,
                watched,
            })
            .await;
    }
}

/// Which of the two streams a result is written to.
const fn watched(stream: PipelineStream) -> Stream {
    match stream {
        PipelineStream::Stdout => Stream::Stdout,
        PipelineStream::Stderr => Stream::Stderr,
    }
}

/// What a host reporting a failed pipeline is saying about the run.
const fn cause_of(error: &ProcessError) -> TerminationCause {
    match error {
        ProcessError::Cancelled => TerminationCause::Cancelled,
        ProcessError::Timeout(_) => TerminationCause::TimedOut,
        ProcessError::NotFound(_) | ProcessError::SpawnFailed(_) => TerminationCause::OutputFailure,
    }
}

/// The refusal a settled cause is reported as.
fn refusal(cause: TerminationCause, limit: usize, reported: String) -> DirectRunError {
    match cause {
        TerminationCause::Cancelled => DirectRunError::Cancelled,
        TerminationCause::TimedOut => DirectRunError::TimedOut,
        TerminationCause::OutputLimit => DirectRunError::OutputLimit(limit),
        TerminationCause::OutputFailure => DirectRunError::OutputFailure(reported),
    }
}

/// A pipeline that never started is reported by what stopped it starting.
fn failed_to_start(error: ProcessError) -> DirectRunError {
    match error {
        ProcessError::NotFound(program) => DirectRunError::ExecutableUnavailable(program),
        ProcessError::Cancelled => DirectRunError::Cancelled,
        ProcessError::Timeout(_) => DirectRunError::TimedOut,
        ProcessError::SpawnFailed(message) => DirectRunError::OutputFailure(message),
    }
}

#[cfg(test)]
mod tests;
