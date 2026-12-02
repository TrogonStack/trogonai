//! Running a command through a shell, and making a result of what it did.
//!
//! What is left is what is actually about running a shell command: how much of
//! the output the result may carry, where the rest of it goes when there is
//! more than that, what somebody watching the run is shown while it runs, and
//! which of several racing reasons a run that stopped early stopped for.

use futures_util::StreamExt;

use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{
    AgentIdentity, CancelToken, Clock, Command, Entropy, ExitStatus, ForegroundSessions, OutputCompleteness, Pipeline,
    PipelineEvent, PipelineEvents, PipelineSpawn, PipelineStream, ProcessError, SessionPhase, SupervisorError,
};
use trogonai_harness_text::is_model_safe;

use crate::command_artifact::{ArtifactError, ArtifactFiles, CommandArtifact, CommandArtifacts};
use crate::command_contract::{
    CommandResultSnapshot, CommandStatus, RunCommandResult, SpilledCommandResultSnapshot, format_command_result,
    format_spilled_command_result,
};
use crate::command_output::Stream;
use crate::direct_execution::RunWatcher;
use crate::direct_output::{CHUNK_EMIT_THRESHOLD_BYTES, CallbackProjection, Delivery, LiveChunk};
use crate::direct_run::{
    RunControl, RunDeadline, Termination, TerminationCause, elapsed_ms, foreground_status, now_ms,
};
use crate::foreground_session::{
    ForegroundLaunchError, LaunchFailureProbe, SetupError, SetupWatch, abandon, await_ready, launch_nonce,
    supervisor_argv,
};
use crate::stream_preview::{StreamPreview, StreamPreviewSnapshot};

mod constants;
pub use constants::SCRIPT_FROM_STDIN_LAUNCHER;

/// Why a shell run has no result to report.
#[derive(Debug, thiserror::Error)]
pub enum ShellRunError {
    /// The run named a program this machine does not have.
    #[error("the program {0} is not on this machine")]
    ExecutableUnavailable(String),
    /// The person asked for the run to stop, and it had said nothing yet.
    #[error("the command was stopped")]
    Cancelled,
    /// The run outlasted the time it was given.
    #[error("the command outlasted the time it was given")]
    TimedOut,
    /// Output past the allowance could not be written to the artifact store the run was given.
    #[error("the command wrote more than could be kept: {0}")]
    Spill(#[source] ArtifactError),
    /// The command could not be started, or could not be read.
    #[error("the command could not be run: {0}")]
    OutputFailure(String),
}

/// What the shell reads on its own standard input.
///
/// Nothing is not the same as nothing yet: a shell given [`Nothing`](Self::Nothing) reads a
/// standard input that is already at its end, and a shell given [`Closed`](Self::Closed) reads
/// a pipe that closes the moment it opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShellInput<'run> {
    /// The empty device: there is no pipe at all.
    #[default]
    Nothing,
    /// A pipe with nothing in it, closed at once.
    Closed,
    /// The command to run, written to the shell and then closed.
    Script(&'run str),
}

impl ShellInput<'_> {
    /// What the pipeline is fed, when it is fed anything.
    fn fed(self) -> Option<Vec<u8>> {
        match self {
            Self::Nothing => None,
            Self::Closed => Some(Vec::new()),
            Self::Script(script) => Some(script.as_bytes().to_vec()),
        }
    }
}

/// What one shell run is given to run with.
#[derive(Debug, Clone)]
pub struct ShellRun<'run> {
    command: &'run str,
    cwd: &'run str,
    argv: &'run [String],
    input: ShellInput<'run>,
    keep_at_most: usize,
    deadline: RunDeadline,
    cancel: CancelToken,
    force: CancelToken,
    projection: CallbackProjection,
    artifacts: Option<&'run dyn CommandArtifacts>,
}

impl<'run> ShellRun<'run> {
    /// A run of `argv` in `cwd`, reported as having been `command`.
    ///
    /// The command and the argv are separate because they are usually not the
    /// same thing: a command run under a confinement policy is spawned as the
    /// policy, and a command handed to a shell on its own input does not appear
    /// in the argv at all. What the model is told about is the command.
    #[must_use]
    pub fn of(command: &'run str, cwd: &'run str, argv: &'run [String]) -> Self {
        Self {
            command,
            cwd,
            argv,
            input: ShellInput::Nothing,
            keep_at_most: usize::MAX,
            deadline: RunDeadline::none(),
            cancel: CancelToken::new(),
            force: CancelToken::new(),
            projection: CallbackProjection::default(),
            artifacts: None,
        }
    }

    /// The same run, with the shell reading `input`.
    #[must_use]
    pub const fn reading(mut self, input: ShellInput<'run>) -> Self {
        self.input = input;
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
    ///
    /// A run with nowhere to spill still runs to the end; past its allowance it
    /// keeps the two ends of each stream and counts what fell between them.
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

    /// The argv as the one command a shell run spawns.
    fn stage(&self) -> Result<Command, ShellRunError> {
        let mut argv = self.argv.iter();
        let Some(program) = argv.next() else {
            return Err(ShellRunError::OutputFailure(
                "a shell run needs something to run".to_owned(),
            ));
        };
        let mut command = Command::new(program.clone());
        command.args = argv.cloned().collect();
        command.cwd = Some(self.cwd.into());
        AgentIdentity::TROGONAI.announce_to(&mut command);
        Ok(command)
    }
}

/// Runs `run`'s command and reports what it did, or why it did not finish.
///
/// # Errors
///
/// Returns [`ShellRunError`] when the command cannot be started, when it stops
/// early with nothing to show for it, or when output past the allowance could
/// not be kept.
pub async fn execute_shell(
    run: &ShellRun<'_>,
    spawn: &dyn PipelineSpawn,
    clock: &dyn Clock,
    watcher: &mut dyn RunWatcher,
) -> Result<RunCommandResult, ShellRunError> {
    Ok(collect_shell(run, spawn, clock, watcher)
        .await?
        .into_result(run.command, run.cwd))
}

/// Runs `run`'s command and reports what it wrote, rather than how it reads.
///
/// A caller that runs a command in order to read its output back, rather than
/// in order to show it to somebody, needs the bytes and not the envelope around
/// them. [`execute_shell`] is this and then the envelope.
///
/// # Errors
///
/// Returns [`ShellRunError`] for the same reasons [`execute_shell`] does.
pub async fn collect_shell(
    run: &ShellRun<'_>,
    spawn: &dyn PipelineSpawn,
    clock: &dyn Clock,
    watcher: &mut dyn RunWatcher,
) -> Result<ShellOutput, ShellRunError> {
    let stage = run.stage()?;
    let started_ms = now_ms(clock);
    if let Some(interruption) = run.control(started_ms).interruption() {
        return Err(refusal(interruption, String::new()));
    }

    let mut pipeline = Pipeline::of(vec![stage])
        .stopped_by(run.cancel.clone())
        .killed_by(run.force.clone());
    if let Some(window) = run.deadline.left_at(started_ms) {
        pipeline = pipeline.within(window);
    }
    if let Some(fed) = run.input.fed() {
        pipeline = pipeline.fed_with(fed);
    }
    let events = spawn.start(pipeline).await.map_err(failed_to_start)?;
    collect_events(events, run, clock, watcher, started_ms, None).await
}

/// What a supervised run watches its supervisor's own complaints with.
///
/// Kept together because the ending and the marker only mean anything to each
/// other: an exit code of 125 on its own is a command that chose to exit 125.
#[derive(Debug)]
struct Supervision {
    probe: LaunchFailureProbe,
    ended: Option<ExitStatus>,
}

/// Reads a running pipeline to its end and makes a result of what it wrote.
///
/// Shared by the plain and the supervised run, because how much output a result
/// carries, where the rest goes, and which racing reason a run stopped for are
/// the same questions either way. The one difference is `supervision`: a
/// supervised run's standard error may begin with the supervisor's own
/// complaint about not being able to start the target at all, and that belongs
/// to nobody's output.
async fn collect_events(
    mut events: PipelineEvents,
    run: &ShellRun<'_>,
    clock: &dyn Clock,
    watcher: &mut dyn RunWatcher,
    started_ms: i64,
    mut supervision: Option<&mut Supervision>,
) -> Result<ShellOutput, ShellRunError> {
    let mut output = OutputCollector::new(run.keep_at_most, run.artifacts);
    let mut emitter = ChunkEmitter::new(run.projection);
    let mut termination = Termination::running();
    let mut reported = String::new();
    let mut ended = None;
    let mut completeness = OutputCompleteness::Complete;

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
            PipelineEvent::Ended {
                status,
                completeness: read,
            } => {
                ended = Some(status);
                completeness = read;
            }
            PipelineEvent::Wrote { stream, bytes, .. } => {
                let stream = watched(stream);
                let bytes = match (stream, supervision.as_deref_mut()) {
                    (Stream::Stderr, Some(supervision)) => {
                        let mut theirs = Vec::new();
                        supervision.probe.append(&bytes, &mut theirs);
                        theirs
                    }
                    _ => bytes,
                };
                if bytes.is_empty() {
                    continue;
                }
                output.append(stream, &bytes).await.map_err(ShellRunError::Spill)?;
                watcher.saw(emitter.append(stream, &bytes)).await;
            }
        }
    }
    // A caller that has stopped reading has stopped the run.
    drop(events);

    if let Some(supervision) = supervision {
        supervision.ended = ended;
        let mut theirs = Vec::new();
        supervision.probe.flush(&mut theirs);
        if !theirs.is_empty() {
            output
                .append(Stream::Stderr, &theirs)
                .await
                .map_err(ShellRunError::Spill)?;
            watcher.saw(emitter.append(Stream::Stderr, &theirs)).await;
        }
    }

    if !termination.is_stopping() {
        let pending = emitter.finish();
        if !pending.is_empty() {
            watcher
                .saw(Delivery {
                    accepted: None,
                    watched: pending,
                })
                .await;
        }
    }

    let duration_ms = elapsed_ms(started_ms, now_ms(clock));
    let cancelled = match termination.cause() {
        Some(TerminationCause::TimedOut) => return Err(ShellRunError::TimedOut),
        Some(TerminationCause::OutputFailure) => {
            return Err(ShellRunError::OutputFailure(reported));
        }
        Some(TerminationCause::Cancelled) => {
            if output.total_bytes() == 0 {
                return Err(ShellRunError::Cancelled);
            }
            // A run with nowhere to spill reports the two ends it kept.
            if output.artifacts.is_some() {
                output.spill().await.map_err(|_| ShellRunError::Cancelled)?;
            }
            true
        }
        Some(TerminationCause::OutputLimit) | None => false,
    };

    let status = match ended {
        Some(status) => foreground_status(status),
        // A run that was stopped was never waited for, so how it ended is not
        // something anybody knows. A run that was not stopped and said nothing
        // about how it ended is a host that did not answer.
        None if cancelled => CommandStatus::Finished,
        None => {
            return Err(ShellRunError::OutputFailure(
                "the command never said how it ended".to_owned(),
            ));
        }
    };

    output
        .finish(status, duration_ms, cancelled, completeness)
        .await
        .map_err(|error| {
            if cancelled {
                ShellRunError::Cancelled
            } else {
                ShellRunError::Spill(error)
            }
        })
}

/// Why a supervised run has no result to report.
#[derive(Debug, thiserror::Error)]
pub enum SupervisedError {
    /// This machine cannot run a command in a session of its own.
    #[error("a session of its own is not something this machine offers: {0}")]
    Unsupported(#[source] SupervisorError),
    /// The supervisor never came up.
    #[error("the command's own session never came up: {0}")]
    Setup(#[source] SetupError),
    /// The supervisor came up and could not become the command.
    #[error("the command could not replace its supervisor: {0}")]
    Launch(#[source] ForegroundLaunchError),
    /// The command ran, and the run itself is what went wrong.
    #[error(transparent)]
    Run(#[from] ShellRunError),
}

/// What a supervised run reaches the machine through.
pub struct SupervisedSeams<'run> {
    /// Where a supervisor is started, and how it is spoken to once it is up.
    pub sessions: &'run dyn ForegroundSessions,
    /// What the setup allowance is measured against.
    pub clock: &'run dyn Clock,
    /// Where the marker nonce comes from.
    pub entropy: &'run dyn Entropy,
    /// Where a cleanup that did not go to plan is noted.
    pub tracer: &'run Tracer,
}

impl std::fmt::Debug for SupervisedSeams<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SupervisedSeams").finish_non_exhaustive()
    }
}

/// Runs `run`'s command in a session of its own and reports what it wrote.
///
/// The command is not started directly: a supervisor of this same program is started, it puts
/// itself in a session of its own, it says so, and only then is it told to become the command.
/// That way a command that spawns children can be stopped as a whole without this process being
/// in the group that is signalled.
///
/// The marker nonce is what keeps the two apart. A supervisor that cannot
/// become the command writes the nonce and the reason and exits 125; a command
/// that writes something looking like that cannot have written the nonce,
/// because it was never told one.
///
/// # Errors
///
/// Returns [`SupervisedError`] when the machine has no sessions, when the
/// supervisor never came up, when the command could not replace it, or for any
/// reason a plain run has no result.
pub async fn collect_supervised_shell(
    run: &ShellRun<'_>,
    seams: &SupervisedSeams<'_>,
    watcher: &mut dyn RunWatcher,
) -> Result<ShellOutput, SupervisedError> {
    let executable = seams.sessions.executable().map_err(SupervisedError::Unsupported)?;
    let started_ms = now_ms(seams.clock);
    if let Some(interruption) = run.control(started_ms).interruption() {
        return Err(refusal(interruption, String::new()).into());
    }

    let nonce = launch_nonce(seams.entropy);
    let whole = supervisor_argv(&executable, &nonce, run.argv);
    let mut argv = whole.iter();
    let program = argv
        .next()
        .ok_or_else(|| ShellRunError::OutputFailure("a shell run needs something to run".to_owned()))?;
    let mut command = Command::new(program.clone());
    command.args = argv.cloned().collect();
    command.cwd = Some(run.cwd.into());
    if let Some(window) = run.deadline.left_at(started_ms) {
        command.timeout = Some(window);
    }

    let mut handle = seams
        .sessions
        .start(command)
        .await
        .map_err(|error| SupervisedError::Run(failed_to_start(error)))?;

    let watch = SetupWatch {
        deadline: run.deadline,
        cancel: &run.cancel,
        clock: seams.clock,
    };
    if let Err(error) = await_ready(handle.as_mut(), &watch).await {
        abandon(handle.as_mut(), SessionPhase::BeforeReady, seams.tracer).await;
        return Err(SupervisedError::Setup(error));
    }

    // From here the supervisor is the head of a session of its own, so what is
    // reached to stop it is the whole group and not just the one process.
    if let Some(interruption) = run.control(now_ms(seams.clock)).interruption() {
        abandon(handle.as_mut(), SessionPhase::GroupReady, seams.tracer).await;
        return Err(refusal(interruption, String::new()).into());
    }

    // A supervisor that has already died is not written to successfully, and
    // that is not itself the answer: what it wrote before dying is.
    let released = handle
        .release(&run.input.fed().unwrap_or_default())
        .await
        .map_err(|error| error.to_string());

    let Some(events) = handle.output() else {
        abandon(handle.as_mut(), SessionPhase::GroupReady, seams.tracer).await;
        return Err(SupervisedError::Run(ShellRunError::OutputFailure(
            released
                .err()
                .unwrap_or_else(|| "the supervisor produced nothing to read".to_owned()),
        )));
    };

    let mut supervision = Supervision {
        probe: LaunchFailureProbe::watching_for(&nonce),
        ended: None,
    };
    let collected = collect_events(events, run, seams.clock, watcher, started_ms, Some(&mut supervision)).await;

    if let Some(error) = supervision.probe.launch_error(supervision.ended) {
        return Err(SupervisedError::Launch(error));
    }
    let output = collected?;
    match released {
        Ok(()) => Ok(output),
        Err(reported) => Err(SupervisedError::Run(ShellRunError::OutputFailure(reported))),
    }
}

/// What a run produced, once nothing more is coming.
#[derive(Debug)]
pub struct ShellOutput {
    /// How the command ended.
    pub status: CommandStatus,
    /// What it wrote to standard output, as far as the result carries it.
    pub stdout: String,
    /// What it wrote to standard error, as far as the result carries it.
    pub stderr: String,
    /// How much it wrote to standard output, before any truncation.
    pub stdout_bytes: usize,
    /// How much it wrote to standard error, before any truncation.
    pub stderr_bytes: usize,
    /// Whether there was more output than the result carries.
    pub truncated: bool,
    /// Where the output went, when it went somewhere.
    pub files: Option<ArtifactFiles>,
    /// The two ends of standard output, kept for a run that spilled.
    pub stdout_preview: StreamPreviewSnapshot,
    /// The two ends of standard error, kept for a run that spilled.
    pub stderr_preview: StreamPreviewSnapshot,
    /// How long it ran.
    pub duration_ms: u64,
    /// Whether the person stopped it after it had written something.
    pub cancelled: bool,
    /// Whether everything it wrote was read before collection ended.
    pub completeness: OutputCompleteness,
}

impl ShellOutput {
    /// The run as the model is shown it.
    #[must_use]
    pub fn into_result(self, command: &str, cwd: &str) -> RunCommandResult {
        let duration_ms = self.duration_ms;
        let cancelled = self.cancelled;
        match self.files {
            Some(files) => format_spilled_command_result(&SpilledCommandResultSnapshot {
                command: command.to_owned(),
                cwd: cwd.to_owned(),
                status: self.status,
                duration_ms: Some(duration_ms),
                stdout_bytes: self.stdout_bytes,
                stderr_bytes: self.stderr_bytes,
                truncated: self.truncated,
                output_file: files.output_file,
                stdout_file: Some(files.stdout_file),
                stderr_file: Some(files.stderr_file),
                stdout_preview: self.stdout_preview,
                stderr_preview: self.stderr_preview,
                cancelled,
            }),
            None => {
                let mut result = format_command_result(&CommandResultSnapshot {
                    command: command.to_owned(),
                    cwd: cwd.to_owned(),
                    status: self.status,
                    stdout_display: self.stdout,
                    stderr_display: self.stderr,
                    stdout_bytes: self.stdout_bytes,
                    stderr_bytes: self.stderr_bytes,
                    output_incomplete: self.completeness.is_incomplete(),
                    duration_ms: Some(duration_ms),
                });
                if let Some(command_result) = result.command_result.as_mut() {
                    command_result.truncated = self.truncated;
                }
                result.cancelled = cancelled;
                result
            }
        }
    }
}

/// What a running command has written, and where it is being kept.
///
/// Output is held in memory until there is more of it than the result may carry, and from then
/// on it is written to an artifact instead. The two ends of each stream are kept the whole way,
/// at a cost that does not depend on how much went past, so a run that spilled can still be
/// reported by what it started with and what it ended with. A run with no artifact to spill
/// into is reported by those two ends alone: it is not stopped for having said too much, since
/// a test runner's verdict or a loader's count is on its last line.
#[derive(Debug)]
struct OutputCollector<'run> {
    keep_at_most: usize,
    artifacts: Option<&'run dyn CommandArtifacts>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    stdout_preview: StreamPreview,
    stderr_preview: StreamPreview,
    stdout_bytes: usize,
    stderr_bytes: usize,
    artifact: Option<Box<dyn CommandArtifact + 'run>>,
}

impl<'run> OutputCollector<'run> {
    fn new(keep_at_most: usize, artifacts: Option<&'run dyn CommandArtifacts>) -> Self {
        let preview_limit = stream_preview_limit(keep_at_most);
        Self {
            keep_at_most,
            artifacts,
            stdout: Vec::new(),
            stderr: Vec::new(),
            stdout_preview: StreamPreview::new(preview_limit),
            stderr_preview: StreamPreview::new(preview_limit),
            stdout_bytes: 0,
            stderr_bytes: 0,
            artifact: None,
        }
    }

    async fn append(&mut self, stream: Stream, bytes: &[u8]) -> Result<(), ArtifactError> {
        if bytes.is_empty() {
            return Ok(());
        }
        match stream {
            Stream::Stdout => {
                self.stdout_bytes += bytes.len();
                self.stdout_preview.append(bytes);
            }
            Stream::Stderr => {
                self.stderr_bytes += bytes.len();
                self.stderr_preview.append(bytes);
            }
        }

        if let Some(artifact) = &mut self.artifact {
            return artifact.append(stream, bytes).await;
        }

        if self.artifacts.is_none() && self.total_bytes() > self.keep_at_most {
            // The previews hold the two ends, and they are what this run reports.
            self.stdout = Vec::new();
            self.stderr = Vec::new();
            return Ok(());
        }
        match stream {
            Stream::Stdout => self.stdout.extend_from_slice(bytes),
            Stream::Stderr => self.stderr.extend_from_slice(bytes),
        }
        if self.total_bytes() > self.keep_at_most {
            self.spill().await?;
        }
        Ok(())
    }

    const fn total_bytes(&self) -> usize {
        self.stdout_bytes + self.stderr_bytes
    }

    /// Starts writing to an artifact, moving what is already held into it.
    ///
    /// Nothing written before the allowance ran out is dropped: the artifact is the whole of
    /// what the command wrote, not the part of it that arrived late.
    async fn spill(&mut self) -> Result<(), ArtifactError> {
        if self.artifact.is_some() {
            return Ok(());
        }
        let Some(artifacts) = self.artifacts else {
            return Err(ArtifactError::Unavailable(
                "this run was given nowhere to write output past its allowance".to_owned(),
            ));
        };
        let mut artifact = artifacts.create().await?;
        if !self.stdout.is_empty() {
            artifact.append(Stream::Stdout, &self.stdout).await?;
        }
        if !self.stderr.is_empty() {
            artifact.append(Stream::Stderr, &self.stderr).await?;
        }
        self.stdout = Vec::new();
        self.stderr = Vec::new();
        self.artifact = Some(artifact);
        Ok(())
    }

    async fn finish(
        self,
        status: CommandStatus,
        duration_ms: u64,
        cancelled: bool,
        completeness: OutputCompleteness,
    ) -> Result<ShellOutput, ArtifactError> {
        let truncated = self.total_bytes() > self.keep_at_most;
        let Some(artifact) = self.artifact else {
            let (stdout, stderr) = if truncated {
                (self.stdout_preview.finish().text(), self.stderr_preview.finish().text())
            } else {
                (
                    String::from_utf8_lossy(&self.stdout).into_owned(),
                    String::from_utf8_lossy(&self.stderr).into_owned(),
                )
            };
            return Ok(ShellOutput {
                status,
                stdout,
                stderr,
                stdout_bytes: self.stdout_bytes,
                stderr_bytes: self.stderr_bytes,
                truncated,
                files: None,
                stdout_preview: StreamPreviewSnapshot::default(),
                stderr_preview: StreamPreviewSnapshot::default(),
                duration_ms,
                cancelled,
                completeness,
            });
        };
        let files = artifact.settle().await?;
        // A run that spilled but stayed inside its allowance has had all of its
        // output counted already, and showing its two ends would read as a
        // truncation that did not happen.
        let (stdout_preview, stderr_preview) = if truncated {
            (self.stdout_preview.finish(), self.stderr_preview.finish())
        } else {
            (StreamPreviewSnapshot::default(), StreamPreviewSnapshot::default())
        };
        Ok(ShellOutput {
            status,
            stdout: String::new(),
            stderr: String::new(),
            stdout_bytes: self.stdout_bytes,
            stderr_bytes: self.stderr_bytes,
            truncated,
            files: Some(files),
            stdout_preview,
            stderr_preview,
            duration_ms,
            cancelled,
            completeness,
        })
    }
}

/// How much of each end of a stream a preview keeps.
///
/// Half the allowance per stream, so the two previews together are never larger than the output
/// they stand in for.
const fn stream_preview_limit(keep_at_most: usize) -> usize {
    if keep_at_most == 0 {
        return 0;
    }
    if keep_at_most / 2 == 0 { 1 } else { keep_at_most / 2 }
}

/// What somebody watching a run is handed, as the run produces it.
///
/// Lines are the unit, because a partial line redrawn by the next chunk is what a terminal does
/// and this is the boundary that has no terminal. A stream writing a long run without a newline
/// is handed over anyway once it reaches [`CHUNK_EMIT_THRESHOLD_BYTES`], so a progress bar is
/// not silence.
#[derive(Debug)]
struct ChunkEmitter {
    projection: CallbackProjection,
    stdout_pending: Vec<u8>,
    stderr_pending: Vec<u8>,
    presentation_suppressed: bool,
}

impl ChunkEmitter {
    const fn new(projection: CallbackProjection) -> Self {
        Self {
            projection,
            stdout_pending: Vec::new(),
            stderr_pending: Vec::new(),
            presentation_suppressed: false,
        }
    }

    /// Stops handing a watcher further chunks after a presentation error.
    ///
    /// Pending bytes are dropped so a broken watcher is not retried on every later read.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "presentation failure hook retained for watcher parity")
    )]
    fn suppress_presentation(&mut self) {
        self.presentation_suppressed = true;
        self.stdout_pending.clear();
        self.stderr_pending.clear();
    }

    fn append(&mut self, stream: Stream, bytes: &[u8]) -> Delivery {
        let accepted = (!bytes.is_empty()).then(|| LiveChunk {
            stream,
            bytes: bytes.to_vec(),
        });
        Delivery {
            accepted,
            watched: self.emit(stream, bytes, false),
        }
    }

    fn finish(&mut self) -> Vec<LiveChunk> {
        let mut chunks = self.emit(Stream::Stdout, &[], true);
        chunks.extend(self.emit(Stream::Stderr, &[], true));
        chunks
    }

    fn emit(&mut self, stream: Stream, bytes: &[u8], flush: bool) -> Vec<LiveChunk> {
        if self.presentation_suppressed {
            return Vec::new();
        }
        let pending = match stream {
            Stream::Stdout => &mut self.stdout_pending,
            Stream::Stderr => &mut self.stderr_pending,
        };
        pending.extend_from_slice(bytes);

        let mut chunks = Vec::new();
        while let Some(newline) = pending.iter().position(|byte| *byte == b'\n') {
            chunks.push(pending.drain(..=newline).collect::<Vec<u8>>());
        }
        let hand_over = if flush {
            !pending.is_empty()
        } else {
            pending.len() >= CHUNK_EMIT_THRESHOLD_BYTES
        };
        if hand_over {
            chunks.push(std::mem::take(pending));
        }

        // A watcher asking for the text a model may be shown is not shown a
        // chunk that is not text. The chunk is dropped rather than repaired,
        // because the bytes around an undecodable one are not more readable for
        // having it spelled out and the file still has all of them.
        let showable = self.projection;
        chunks
            .into_iter()
            .filter(|chunk| showable == CallbackProjection::Raw || is_model_safe(chunk))
            .map(|bytes| LiveChunk { stream, bytes })
            .collect()
    }
}

/// Which of the two streams a result is written to.
const fn watched(stream: PipelineStream) -> Stream {
    match stream {
        PipelineStream::Stdout => Stream::Stdout,
        PipelineStream::Stderr => Stream::Stderr,
    }
}

/// What a host reporting a failed command is saying about the run.
const fn cause_of(error: &ProcessError) -> TerminationCause {
    match error {
        ProcessError::Cancelled => TerminationCause::Cancelled,
        ProcessError::Timeout(_) => TerminationCause::TimedOut,
        ProcessError::NotFound(_) | ProcessError::SpawnFailed(_) => TerminationCause::OutputFailure,
    }
}

/// The refusal a settled cause is reported as.
fn refusal(cause: TerminationCause, reported: String) -> ShellRunError {
    match cause {
        TerminationCause::Cancelled => ShellRunError::Cancelled,
        TerminationCause::TimedOut => ShellRunError::TimedOut,
        TerminationCause::OutputLimit | TerminationCause::OutputFailure => ShellRunError::OutputFailure(reported),
    }
}

/// A command that never started is reported by what stopped it starting.
fn failed_to_start(error: ProcessError) -> ShellRunError {
    match error {
        ProcessError::NotFound(program) => ShellRunError::ExecutableUnavailable(program),
        ProcessError::Cancelled => ShellRunError::Cancelled,
        ProcessError::Timeout(_) => ShellRunError::TimedOut,
        ProcessError::SpawnFailed(message) => ShellRunError::OutputFailure(message),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod supervised_tests;
