//! No [`trogonai_harness_host::CancelToken`] appears anywhere in this file. Nothing here
//! needs one: a losing branch of a `select` is simply dropped once the
//! winning branch resolves, which is sufficient cancellation for every race
//! this file builds, including the one exception that is not built from
//! `race_step` at all, [`accept_marker`]'s busy-wait, which needs no
//! cancellation of its own because it has nothing running concurrently with
//! it besides the shared, already-cooperatively-driven watchdog reborrow.

use std::cell::Cell;
use std::future::Future;
use std::path::PathBuf;
use std::pin::{Pin, pin};
use std::time::Duration;

use futures_util::future::{Either, select};
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::clock::Timer;
use trogonai_harness_host::foreground_child::{ForegroundChild, ForegroundChildError, ForegroundTerm};
use trogonai_harness_host::private_listener::PrivateListener;
use trogonai_harness_host::standard_input::StandardInput;
use trogonai_harness_host::standard_output::StandardOutput;
use trogonai_harness_host::terminal_echo::TerminalEcho;

use super::control::{
    ControlKind, ControlPhase, MarkerKind, accept_marker_transition, control_finished, write_control_fd,
};
use super::{CONTROL_NONCE_LEN, CONTROL_POLL_MS, MARKER_FRAME_LEN, MARKER_FRAME_TIMEOUT_MS};

use crate::native_session::constants::WAIT_POLL;

/// Everything [`accept_marker`] and [`run_control_loop`] need from the host
/// besides the child, its output, and its stdin, gathered the way
/// `tmux_session`'s own `LauncherSeams` gathers what its control loop needs.
///
/// `pub`, not `pub(crate)`: this, [`LauncherControlConfig`],
/// [`LauncherControlFailed`], [`LauncherControlOutcome`] and
/// [`run_launcher_control`] itself all cross the `trogonai-harness-terminal` crate
/// boundary, the same way [`super::super::host::Registry`] does, because
/// `runLauncher`'s own tail, binding the control socket and composing this
/// crate's control loop with `trogonai-harness-host-native`'s `run_launcher_tail`, can
/// only live in `trogonai-harness-cli`, the one crate allowed to depend on both.
pub struct LauncherControlSeams<'a> {
    /// Accepts marker connections on the native control socket.
    pub listener: &'a dyn PrivateListener,
    /// Deletes the bootstrap script and the queued command's file once each has been consumed,
    /// and the control socket once the handshake is finished.
    pub files: &'a dyn FileSystem,
    /// Toggles echo back on for the terminal the launcher is about to hand
    /// to the shell it started, once that shell reports itself ready.
    pub echo: &'a dyn TerminalEcho,
    /// Waits between polls, for both [`watch_for_child_exit`] and
    /// [`accept_marker`]'s release busy-wait.
    pub timer: &'a dyn Timer,
}

/// The part of a `LauncherConfig` [`run_control_loop`] and [`accept_marker`]
/// need once the control socket is already bound and the child already
/// started: the paths it authenticates against and cleans up, and the
/// child's own pid.
pub struct LauncherControlConfig {
    /// Deleted once the marker handshake reaches a phase
    /// [`control_finished`] agrees is final.
    pub control_path: PathBuf,
    /// Deleted once the launched shell reports itself ready.
    pub bootstrap_path: PathBuf,
    /// What every accepted marker frame must present to be accepted at all.
    pub nonce: [u8; CONTROL_NONCE_LEN],
    /// Deleted once a queued command is confirmed started. `None` when no
    /// command was queued, exactly `self.command_path == null` in the
    /// reference.
    pub command_path: Option<PathBuf>,
    /// Reported on every control frame this loop writes.
    pub child_pid: u32,
}

/// The launcher control handshake could not complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LauncherControlFailed;

/// The mutable I/O [`accept_marker`] needs, gathered into one argument so it
/// takes one fewer than clippy's own limit on how many a function may
/// declare.
struct LauncherControlRuntime<'a> {
    child: &'a mut dyn ForegroundChild,
    output: &'a mut dyn StandardOutput,
    watchdog: Pin<&'a mut dyn Future<Output = WatchdogOutcome>>,
    state: &'a WatchdogState,
}

/// What [`run_control_loop`] reached once it stopped without failing: the
/// phase the marker handshake was in, and, when a race against the child
/// already answered it, the term the child ended with.
///
/// Deciding whether that phase makes `watcher_term` (or a term this
/// struct's caller still has to fetch with its own
/// `child.wait(ForegroundRace::ReadOnly)`, when `watcher_term` is `None`)
/// trustworthy enough to report as the session's real outcome, versus
/// `startup_failed`, is `runLauncher`'s own tail's job once it exists, the
/// same `trusted_term` judgment tmux's own control loop makes for itself.
pub struct LauncherControlOutcome {
    /// Where the marker handshake stood when the loop stopped.
    pub phase: ControlPhase,
    /// The child's own termination, when a race against it is what stopped
    /// the loop rather than the handshake reaching a final phase on its own.
    pub watcher_term: Option<Result<ForegroundTerm, ForegroundChildError>>,
}

/// What one call to [`watch_host_stdin`] resolved for: only ever the host
/// closing its end, since a release byte updates [`WatchdogState`] and
/// keeps reading rather than resolving.
pub(crate) enum WatchdogOutcome {
    /// The host's own end of the launcher's stdin closed, or reading it
    /// failed outright. [`WatchdogState::host_closed`] is already set by
    /// the time this is returned.
    HostClosed,
}

/// What [`watch_host_stdin`] updates in place of `LauncherWatchdog`'s two
/// atomics.
#[derive(Debug, Default)]
pub(crate) struct WatchdogState {
    /// Set once a [`super::COMMAND_RELEASE_BYTE`] arrives on the host's
    /// stdin.
    command_released: Cell<bool>,
    /// Set once the host's stdin closes or fails to read.
    host_closed: Cell<bool>,
}

/// `LauncherWatchdog.run`, rewritten as a future a caller races instead of a
/// second thread it joins.
async fn watch_host_stdin(input: &mut dyn StandardInput, state: &WatchdogState) -> WatchdogOutcome {
    let mut byte = [0u8; 1];
    loop {
        match input.read(&mut byte).await {
            Ok(0) | Err(_) => {
                state.host_closed.set(true);
                return WatchdogOutcome::HostClosed;
            }
            Ok(_) => {
                if byte[0] == super::COMMAND_RELEASE_BYTE {
                    state.command_released.set(true);
                }
            }
        }
    }
}

/// What won a race between one control-loop step, a disposable
/// [`watch_for_child_exit`], and the persistent [`watch_host_stdin`]
/// reborrow.
enum Raced<T> {
    /// The step itself finished first.
    Finished(T),
    /// The child had already ended.
    ChildExited(Result<ForegroundTerm, ForegroundChildError>),
    /// The host's stdin closed. [`WatchdogState::host_closed`] is already
    /// set by the time this is returned.
    HostClosed,
}

/// Runs `operation` alongside a fresh [`watch_for_child_exit`] and the
/// caller's own persistent watchdog reborrow, answering whichever resolves
/// first.
///
/// A fresh child watcher every call, matching
/// `tmux_session::run_launcher::race_against_child`: none of these are
/// reusable across an `await`. `watchdog` is the one exception, reborrowed
/// by the caller at every call rather than constructed fresh, since it is
/// the same [`watch_host_stdin`] the whole control loop shares for as long
/// as it runs.
async fn race_step<T>(
    operation: impl Future<Output = T>,
    child: &mut dyn ForegroundChild,
    watchdog: Pin<&mut dyn Future<Output = WatchdogOutcome>>,
    timer: &dyn Timer,
    poll: Duration,
) -> Raced<T> {
    let watcher = watch_for_child_exit(child, timer, poll);
    match select(select(pin!(operation), pin!(watcher)), watchdog).await {
        Either::Left((Either::Left((value, _)), _)) => Raced::Finished(value),
        Either::Left((Either::Right((term, _)), _)) => Raced::ChildExited(term),
        Either::Right((WatchdogOutcome::HostClosed, _)) => Raced::HostClosed,
    }
}

/// Polls `child` for exit between sleeps of `poll`.
async fn watch_for_child_exit(
    child: &mut dyn ForegroundChild,
    timer: &dyn Timer,
    poll: Duration,
) -> Result<ForegroundTerm, ForegroundChildError> {
    loop {
        if let Some(term) = child.try_wait().await? {
            return Ok(term);
        }
        timer.sleep(poll).await;
    }
}

/// `LauncherWatchdog.run` and `LauncherControl.run`/`.runInner`, run
/// together: pins one [`watch_host_stdin`] for the lifetime of the control
/// loop and hands [`run_control_loop`] a reborrow of it at every blocking
/// point.
///
/// # Errors
///
/// Returns [`LauncherControlFailed`] wherever `LauncherControl.run`'s own
/// `catch` would have set `self.failed = true`.
pub async fn run_launcher_control(
    seams: &LauncherControlSeams<'_>,
    config: &LauncherControlConfig,
    child: &mut dyn ForegroundChild,
    output: &mut dyn StandardOutput,
    stdin: &mut dyn StandardInput,
) -> Result<LauncherControlOutcome, LauncherControlFailed> {
    let state = WatchdogState::default();
    let watchdog = pin!(watch_host_stdin(stdin, &state));
    run_control_loop(seams, config, child, output, watchdog, &state).await
}

/// `LauncherControl.run` and `.runInner`: accepts marker connections and
/// records what they report until the marker handshake reaches a phase
/// [`control_finished`] agrees is final, or the child ends, or the host's
/// stdin closes first.
async fn run_control_loop(
    seams: &LauncherControlSeams<'_>,
    config: &LauncherControlConfig,
    child: &mut dyn ForegroundChild,
    output: &mut dyn StandardOutput,
    mut watchdog: Pin<&mut dyn Future<Output = WatchdogOutcome>>,
    state: &WatchdogState,
) -> Result<LauncherControlOutcome, LauncherControlFailed> {
    let poll = Duration::from_millis(u64::try_from(CONTROL_POLL_MS).unwrap_or(50));
    let accept_within = poll;
    let receive_within = Duration::from_millis(u64::try_from(MARKER_FRAME_TIMEOUT_MS).unwrap_or(5_000));

    let mut phase = ControlPhase::AwaitingShell;

    loop {
        let mut connection = match race_step(
            seams.listener.accept(accept_within),
            child,
            watchdog.as_mut(),
            seams.timer,
            poll,
        )
        .await
        {
            Raced::ChildExited(term) => {
                return Ok(LauncherControlOutcome {
                    phase,
                    watcher_term: Some(term),
                });
            }
            Raced::HostClosed => {
                child.terminate().await;
                return Err(LauncherControlFailed);
            }
            Raced::Finished(Ok(Some(connection))) => connection,
            Raced::Finished(Ok(None) | Err(_)) => continue,
        };

        let bytes = match race_step(
            connection.receive_exact(MARKER_FRAME_LEN, receive_within),
            child,
            watchdog.as_mut(),
            seams.timer,
            poll,
        )
        .await
        {
            Raced::ChildExited(term) => {
                return Ok(LauncherControlOutcome {
                    phase,
                    watcher_term: Some(term),
                });
            }
            Raced::HostClosed => {
                child.terminate().await;
                return Err(LauncherControlFailed);
            }
            Raced::Finished(Ok(bytes)) => bytes,
            Raced::Finished(Err(_)) => continue,
        };

        if bytes.len() != MARKER_FRAME_LEN || bytes[..CONTROL_NONCE_LEN] != config.nonce[..] {
            continue;
        }
        let kind = match bytes[CONTROL_NONCE_LEN] {
            1 => MarkerKind::ShellReady,
            2 => MarkerKind::CommandStarted,
            _ => continue,
        };

        match accept_marker(
            seams,
            config,
            &mut phase,
            kind,
            LauncherControlRuntime {
                child: &mut *child,
                output: &mut *output,
                watchdog: watchdog.as_mut(),
                state,
            },
        )
        .await
        {
            Ok(false) => continue,
            Err(LauncherControlFailed) => return Err(LauncherControlFailed),
            Ok(true) => {}
        }

        let finished = control_finished(phase, config.command_path.is_some());
        if finished {
            let _ = seams.files.remove(&config.control_path).await;
        }
        if connection.respond(&[1]).await.is_err() {
            return Err(LauncherControlFailed);
        }
        if finished {
            return Ok(LauncherControlOutcome {
                phase,
                watcher_term: None,
            });
        }
    }
}

/// `LauncherControl.acceptMarker`: the phase transition one marker frame
/// drives, plus the I/O around it the guard and the next phase in
/// [`accept_marker_transition`] deliberately leave out.
async fn accept_marker(
    seams: &LauncherControlSeams<'_>,
    config: &LauncherControlConfig,
    phase: &mut ControlPhase,
    kind: MarkerKind,
    mut runtime: LauncherControlRuntime<'_>,
) -> Result<bool, LauncherControlFailed> {
    let Some(next_phase) = accept_marker_transition(*phase, kind, config.command_path.is_some()) else {
        return Ok(false);
    };

    match kind {
        MarkerKind::ShellReady => {
            let _ = seams.echo.set_echo(true);
            let _ = seams.files.remove(&config.bootstrap_path).await;
            write_control_fd(runtime.output, ControlKind::ShellReady, config.child_pid)
                .await
                .map_err(|_| LauncherControlFailed)?;
        }
        MarkerKind::CommandStarted => {
            if let Some(command_path) = &config.command_path {
                let _ = seams.files.remove(command_path).await;
            }
            write_control_fd(runtime.output, ControlKind::CommandStarted, config.child_pid)
                .await
                .map_err(|_| LauncherControlFailed)?;

            while !runtime.state.command_released.get() {
                if runtime.state.host_closed.get() {
                    runtime.child.terminate().await;
                    return Err(LauncherControlFailed);
                }
                let _ = select(pin!(seams.timer.sleep(WAIT_POLL)), runtime.watchdog.as_mut()).await;
            }
        }
    }

    *phase = next_phase;
    Ok(true)
}

#[cfg(test)]
mod tests;
