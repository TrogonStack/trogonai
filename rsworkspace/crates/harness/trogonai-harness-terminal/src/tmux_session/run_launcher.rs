//! Running the launcher process end to end: `runLauncher`, `LauncherControl.run`

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::{Either, select};
use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_host::foreground_child::{
    ForegroundChild, ForegroundChildError, ForegroundChildren, ForegroundRace, ForegroundTerm,
};
use trogonai_harness_host::private_file::PrivateFileError;
use trogonai_harness_host::private_listener::{PrivateListener, PrivateListenerError, PrivateListeners};
use trogonai_harness_host::process::{Command, ProcessSpawn};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_host::{CancelToken, Clock, Environment, FileSystem, FsError, PrivateFiles, Timer};

use super::{
    ControlPhase, FileSeams, FrameOutcome, InvalidTmuxLauncherConfigError, LauncherConfig, LifecycleKind, PeerDeadline,
    WriteLifecycleError, handle_marker_frame, is_launcher_mode, validate_launcher_config, wait_for_signal,
    write_lifecycle, write_tmux_buffer,
};

/// Everything [`run_launcher`] and [`run_control_loop`] reach the host
/// through, gathered the way [`FileSeams`] gathers what the pure file
/// functions need.
pub struct LauncherSeams<'a> {
    /// Ordinary file access, and the signal-file probes [`wait_for_signal`]
    /// makes.
    pub files: &'a dyn FileSystem,
    /// Writes the bootstrap script, the queued command, and every artifact
    /// [`super::files`]'s pure functions write through [`FileSeams`].
    pub private_files: &'a dyn PrivateFiles,
    /// Captures the launched shell's process instance token.
    pub processes: &'a dyn BackgroundProcesses,
    /// Runs the two `tmux` invocations an interactive startup source is
    /// loaded through.
    pub command_spawn: &'a dyn ProcessSpawn,
    /// Binds the control socket the marker protocol is authenticated over.
    pub listeners: &'a dyn PrivateListeners,
    /// Starts the launched command in its own process group.
    pub foreground_children: &'a dyn ForegroundChildren,
    /// Reads monotonic time for every [`PeerDeadline`].
    pub clock: &'a dyn Clock,
    /// Reads the deadline-shortening test override.
    pub environment: &'a dyn Environment,
    /// Waits between polls, without blocking a real thread.
    pub timer: &'a dyn Timer,
    /// Records foreground handoff failures.
    pub tracer: &'a Arc<Tracer>,
}

impl<'a> LauncherSeams<'a> {
    /// The narrower bundle [`super::files`]'s and [`super::launcher`]'s pure
    /// functions take.
    fn file_seams(&self) -> FileSeams<'a> {
        FileSeams {
            files: self.files,
            private_files: self.private_files,
            processes: self.processes,
            timer: self.timer,
        }
    }
}

/// Why [`run_launcher`] could not run the launcher through to its control
/// loop.
#[derive(Debug, thiserror::Error)]
pub enum RunLauncherError {
    /// The host does not support this terminal backend.
    #[error("this host cannot back a tmux terminal")]
    Unsupported,
    /// The launcher arguments, path, or identity are invalid.
    #[error("that is not a valid launcher invocation")]
    InvalidInvocation,
    /// A launcher file could not be read, probed, or removed.
    #[error("a launcher file operation failed: {0}")]
    Io(#[from] FsError),
    /// The launcher configuration is not well-formed JSON.
    #[error("the launcher configuration is not valid JSON: {0}")]
    ConfigMalformed(String),
    /// The launcher configuration did not pass [`validate_launcher_config`].
    #[error(transparent)]
    ConfigInvalid(#[from] InvalidTmuxLauncherConfigError),
    /// The bootstrap script could not be written.
    #[error("the launcher's bootstrap script could not be written: {0}")]
    BootstrapWrite(PrivateFileError),
    /// The queued command's text could not be written.
    #[error("the launcher's queued command could not be written: {0}")]
    CommandWrite(PrivateFileError),
    /// The control socket could not be bound.
    #[error("the control socket could not be bound: {0}")]
    ControlBind(PrivateListenerError),
    /// A lifecycle frame could not be appended.
    #[error(transparent)]
    Lifecycle(#[from] WriteLifecycleError),
}

/// `runLauncher`: reads and validates the launcher configuration, starts the
/// configured command, hands it the terminal, and runs the marker control
/// loop until the command ends or the shell it started is judged untrusted.
///
/// # Errors
///
/// Returns [`RunLauncherError::Unsupported`] when this host cannot back a tmux terminal at all.
/// Returns [`RunLauncherError`] when `args` does not invoke the launcher, its configuration
/// could not be read, parsed, or validated, or a step before the command was started failed
/// outright.
pub async fn run_launcher(seams: &LauncherSeams<'_>, args: &[String]) -> Result<(), RunLauncherError> {
    if !crate::host::is_supported() {
        return Err(RunLauncherError::Unsupported);
    }
    if !is_launcher_mode(args) {
        return Err(RunLauncherError::InvalidInvocation);
    }
    let config_path = Path::new(args[2].as_str());
    if !config_path.is_absolute() {
        return Err(RunLauncherError::InvalidInvocation);
    }

    let bytes = seams.files.read(config_path).await?;
    let config: LauncherConfig =
        serde_json::from_slice(&bytes).map_err(|error| RunLauncherError::ConfigMalformed(error.to_string()))?;
    validate_launcher_config(&config)?;
    let _ = seams.files.remove(config_path).await;

    let outcome = run_prepared_launcher(seams, &config).await;

    let _ = seams.files.remove(Path::new(&config.bootstrap_path)).await;
    if let Some(command_path) = &config.command_path {
        let _ = seams.files.remove(Path::new(command_path)).await;
    }
    let _ = seams.files.remove(Path::new(&config.control_path)).await;

    outcome
}

/// The rest of `runLauncher`, once its configuration is in hand: writing the
/// bootstrap script and any queued command, binding the control socket,
/// waiting on the manifest and release signals, starting the command, and
/// handing it the terminal, before delegating to [`run_control_loop`].
async fn run_prepared_launcher(seams: &LauncherSeams<'_>, config: &LauncherConfig) -> Result<(), RunLauncherError> {
    seams
        .private_files
        .write(Path::new(&config.bootstrap_path), config.bootstrap.as_bytes())
        .await
        .map_err(RunLauncherError::BootstrapWrite)?;
    if let Some(command) = &config.command {
        let command_path = config
            .command_path
            .as_deref()
            .expect("validate_launcher_config requires command_path whenever command is set");
        seams
            .private_files
            .write(Path::new(command_path), command.as_bytes())
            .await
            .map_err(RunLauncherError::CommandWrite)?;
    }

    let listener = seams
        .listeners
        .bind(Path::new(&config.control_path))
        .await
        .map_err(RunLauncherError::ControlBind)?;

    let file_seams = seams.file_seams();
    let lifecycle_path = Path::new(&config.lifecycle_path);
    wait_for_signal(&file_seams, Path::new(&config.manifest_ready_path)).await?;
    write_lifecycle(&file_seams, lifecycle_path, LifecycleKind::Prepared, 0).await?;
    wait_for_signal(&file_seams, Path::new(&config.release_path)).await?;

    let mut child = match seams.foreground_children.spawn(build_command(config)).await {
        Ok(child) => child,
        Err(_) => return write_startup_failed(&file_seams, lifecycle_path, 1).await,
    };
    let child_pid = child.pid().get();

    if child.hand_terminal().await.is_err() {
        trace_log!(
            seams.tracer,
            "terminal_host",
            "tmux foreground handoff failed pid={child_pid}"
        );
        child.terminate().await;
        return write_startup_failed(&file_seams, lifecycle_path, 3).await;
    }
    if child.resume().await.is_err() {
        child.terminate().await;
        return write_startup_failed(&file_seams, lifecycle_path, 3).await;
    }

    if let Some(source) = &config.interactive_source {
        let wrote = write_tmux_buffer(
            seams.command_spawn,
            &config.tmux_socket,
            &config.tmux_target,
            &config.control_nonce,
            source.as_bytes(),
            false,
        )
        .await;
        if wrote.is_err() {
            child.terminate().await;
            return write_startup_failed(&file_seams, lifecycle_path, 3).await;
        }
    }

    run_control_loop(seams, config, listener.as_ref(), child.as_mut(), child_pid)
        .await
        .map_err(RunLauncherError::from)
}

async fn write_startup_failed(
    file_seams: &FileSeams<'_>,
    lifecycle_path: &Path,
    value: u32,
) -> Result<(), RunLauncherError> {
    write_lifecycle(file_seams, lifecycle_path, LifecycleKind::StartupFailed, value).await?;
    Ok(())
}

/// The command `runLauncher` starts: `argv[0]` as the program, the rest as
/// its arguments, run in `cwd`.
fn build_command(config: &LauncherConfig) -> Command {
    let mut argv = config.argv.iter();
    let program = argv.next().cloned().unwrap_or_default();
    let mut command = Command::new(program).current_dir(PathBuf::from(&config.cwd));
    for arg in argv {
        command = command.arg(arg.clone());
    }
    command
}

/// `LauncherControl.run` and `LauncherControl.runInner`: accepts marker
/// connections and records what they report until the launched command
/// starts, the shell is ready with no command queued, or the command ends
/// first.
///
/// Writes the final lifecycle frame itself and returns `Ok(())` either way;
/// only a lifecycle write failing at all is an error here.
///
/// # Errors
///
/// Returns [`WriteLifecycleError`] when the final lifecycle frame could not
/// be appended.
async fn run_control_loop(
    seams: &LauncherSeams<'_>,
    config: &LauncherConfig,
    listener: &dyn PrivateListener,
    child: &mut dyn ForegroundChild,
    child_pid: i32,
) -> Result<(), WriteLifecycleError> {
    let file_seams = seams.file_seams();
    let cancel = CancelToken::new();
    let poll = Duration::from_millis(u64::try_from(super::DEADLINE_POLL_MS).unwrap_or(50));
    let lifecycle_path = Path::new(&config.lifecycle_path);

    let mut phase = ControlPhase::AwaitingShell;
    let mut phase_arrival = PeerDeadline::init(super::MARKER_SHELL_START_DEADLINE_MS, seams.clock, seams.environment);
    let mut failed = false;
    let mut watcher_term: Option<Result<ForegroundTerm, ForegroundChildError>> = None;

    'control: loop {
        let within = match phase_arrival.remaining(seams.clock) {
            Ok(remaining_ms) => Duration::from_millis(u64::try_from(remaining_ms).unwrap_or(0)),
            Err(_) => {
                failed = true;
                break 'control;
            }
        };

        // Cancellation point 1: accepting the next marker connection races
        // the watcher noticing the command has already ended.
        let mut connection = match race_against_child(listener.accept(within), child, seams.timer, poll, &cancel).await
        {
            Raced::ChildExited(term) => {
                watcher_term = Some(term);
                break 'control;
            }
            Raced::Finished(Ok(Some(connection))) => connection,
            Raced::Finished(Ok(None) | Err(_)) => {
                failed = true;
                break 'control;
            }
        };

        let receive_within = match PeerDeadline::init(
            super::MARKER_CONNECTED_FRAME_DEADLINE_MS,
            seams.clock,
            seams.environment,
        )
        .remaining(seams.clock)
        {
            Ok(remaining_ms) => Duration::from_millis(u64::try_from(remaining_ms).unwrap_or(0)),
            Err(_) => {
                failed = true;
                break 'control;
            }
        };

        // Cancellation point 2: reading the frame off an accepted
        // connection. A `receive_exact` failure is treated as a rejected
        // frame rather than a genuine failure; see this module's doc for
        // why that is the more conservative of the two reference behaviors
        // this seam cannot tell apart.
        let bytes = match race_against_child(
            connection.receive_exact(super::MARKER_FRAME_LEN, receive_within),
            child,
            seams.timer,
            poll,
            &cancel,
        )
        .await
        {
            Raced::ChildExited(term) => {
                watcher_term = Some(term);
                break 'control;
            }
            Raced::Finished(Ok(bytes)) => bytes,
            Raced::Finished(Err(_)) => continue 'control,
        };
        let Ok(frame) = <[u8; super::MARKER_FRAME_LEN]>::try_from(bytes.as_slice()) else {
            continue 'control;
        };

        let previous_phase = phase;
        // Cancellation point 3: recording what the frame means, which may
        // itself block inside `wait_for_signal_before_deadline` waiting for
        // a queued command to be released.
        let outcome = match race_against_child(
            handle_marker_frame(
                &file_seams,
                seams.clock,
                seams.environment,
                config,
                child_pid,
                &mut phase,
                &frame,
                &cancel,
            ),
            child,
            seams.timer,
            poll,
            &cancel,
        )
        .await
        {
            Raced::ChildExited(term) => {
                watcher_term = Some(term);
                break 'control;
            }
            Raced::Finished(Ok(outcome)) => outcome,
            Raced::Finished(Err(_)) => {
                failed = true;
                break 'control;
            }
        };

        match outcome {
            FrameOutcome::Closed => {}
            FrameOutcome::Acknowledged { finished } => {
                if connection.respond(&[1]).await.is_err() {
                    failed = true;
                    break 'control;
                }
                if finished {
                    break 'control;
                }
            }
        }

        if phase != previous_phase {
            phase_arrival = PeerDeadline::init(
                super::MARKER_COMMAND_ARRIVAL_DEADLINE_MS,
                seams.clock,
                seams.environment,
            );
        }
    }

    if failed {
        return write_lifecycle(&file_seams, lifecycle_path, LifecycleKind::StartupFailed, 3).await;
    }

    let term = match watcher_term {
        Some(Ok(term)) => term,
        Some(Err(_)) => {
            return write_lifecycle(&file_seams, lifecycle_path, LifecycleKind::StartupFailed, 3).await;
        }
        None => match child.wait(ForegroundRace::ReadOnly).await {
            Ok(term) => term,
            Err(_) => {
                return write_lifecycle(&file_seams, lifecycle_path, LifecycleKind::StartupFailed, 3).await;
            }
        },
    };

    let trusted_term =
        phase == ControlPhase::CommandStarted || (phase == ControlPhase::ShellReady && config.command.is_none());
    if !trusted_term {
        return write_lifecycle(&file_seams, lifecycle_path, LifecycleKind::StartupFailed, 2).await;
    }

    match term {
        ForegroundTerm::Exited(code) => {
            write_lifecycle(
                &file_seams,
                lifecycle_path,
                LifecycleKind::CommandExited,
                u32::try_from(code).unwrap_or_default(),
            )
            .await
        }
        ForegroundTerm::Signaled(signal) => {
            write_lifecycle(
                &file_seams,
                lifecycle_path,
                LifecycleKind::CommandSignal,
                u32::try_from(signal).unwrap_or_default(),
            )
            .await
        }
        ForegroundTerm::Unknown(_) => write_lifecycle(&file_seams, lifecycle_path, LifecycleKind::InvalidTerm, 0).await,
    }
}

/// What won a race between one control-loop step and the command watcher.
enum Raced<T> {
    /// The step itself finished first.
    Finished(T),
    /// The watcher noticed the command had already ended.
    ChildExited(Result<ForegroundTerm, ForegroundChildError>),
}

/// Runs `operation` alongside [`watch_for_child_exit`], answering whichever
/// resolves first.
///
/// A fresh watcher every call, matching every other future this races
/// against it: none of these are reusable across an `await`, and a caller
/// looping over several steps constructs one race at a time rather than
/// trying to share a watcher between them.
async fn race_against_child<T>(
    operation: impl Future<Output = T>,
    child: &mut dyn ForegroundChild,
    timer: &dyn Timer,
    poll: Duration,
    cancel: &CancelToken,
) -> Raced<T> {
    let watcher = watch_for_child_exit(child, timer, poll, cancel);
    match select(pin!(operation), pin!(watcher)).await {
        Either::Left((value, _)) => Raced::Finished(value),
        Either::Right((term, _)) => Raced::ChildExited(term),
    }
}

/// Polls `child` for exit between sleeps of `poll`, cancelling `cancel` the
/// moment it has ended.
///
/// `poll` is [`super::DEADLINE_POLL_MS`] wherever this is actually used, so a dead command is
/// noticed at most one such interval after the fact.
///
/// # Errors
///
/// Returns [`ForegroundChildError`] when `child` could not be checked.
async fn watch_for_child_exit(
    child: &mut dyn ForegroundChild,
    timer: &dyn Timer,
    poll: Duration,
    cancel: &CancelToken,
) -> Result<ForegroundTerm, ForegroundChildError> {
    loop {
        if let Some(term) = child.try_wait().await? {
            cancel.cancel();
            return Ok(term);
        }
        timer.sleep(poll).await;
    }
}

#[cfg(test)]
mod tests;
