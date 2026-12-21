//! What the launcher process does with a marker frame once one arrives, and
//! how it loads text into a running tmux pane.

use std::path::Path;

use trogonai_harness_host::process::{Command, ProcessError, ProcessSpawn};
use trogonai_harness_host::{CancelToken, Clock, Environment};

use super::{
    ControlPhase, FileSeams, LauncherConfig, LifecycleKind, MarkerKind, PeerDeadline, TmuxCommandError,
    TmuxCommandFailedError, TmuxUnavailableError, WaitForSignalError, WriteLifecycleError, WriteShellIdentityError,
    run_tmux_no_output, wait_for_signal_before_deadline, write_lifecycle, write_shell_identity,
};

/// Why [`write_tmux_buffer`] could not load text into a running tmux pane.
#[derive(Debug, thiserror::Error)]
pub(crate) enum WriteTmuxBufferError {
    /// One of the two `tmux` invocations this makes did not run, or ran and
    /// exited without success.
    #[error(transparent)]
    Command(#[from] TmuxCommandError),
}

/// Loads `bytes` into a tmux buffer named `buffer_name`, then pastes it into
/// `target`, deleting the buffer again if the paste failed.
pub(crate) async fn write_tmux_buffer(
    processes: &dyn ProcessSpawn,
    socket: &str,
    target: &str,
    buffer_name: &str,
    bytes: &[u8],
    paste: bool,
) -> Result<(), WriteTmuxBufferError> {
    let mut load = Command::new("tmux")
        .arg("-S")
        .arg(socket)
        .arg("-f")
        .arg("/dev/null")
        .arg("load-buffer")
        .arg("-b")
        .arg(buffer_name)
        .arg("-");
    load.stdin = Some(bytes.to_vec());
    let output = processes.run(load).await.map_err(|error| match error {
        ProcessError::NotFound(_) => TmuxCommandError::from(TmuxUnavailableError),
        other => TmuxCommandError::from(other),
    })?;
    if !output.status.is_success() {
        return Err(TmuxCommandError::from(TmuxCommandFailedError).into());
    }

    let mut paste_args: Vec<&str> = vec!["paste-buffer", "-d"];
    if paste {
        paste_args.push("-p");
    }
    paste_args.extend(["-b", buffer_name, "-t", target]);
    if let Err(error) = run_tmux_no_output(processes, socket, &paste_args).await {
        let _ = run_tmux_no_output(processes, socket, &["delete-buffer", "-b", buffer_name]).await;
        return Err(error.into());
    }
    Ok(())
}

/// Decodes one marker frame: the nonce check and kind byte at the top of
/// `LauncherControl.handleStream`.
///
/// `None` when the nonce does not match `control_nonce`, or the kind byte
/// names nothing [`MarkerKind`] has.
pub(crate) fn decode_marker_frame(frame: &[u8; super::MARKER_FRAME_LEN], control_nonce: &str) -> Option<MarkerKind> {
    if control_nonce.as_bytes() != &frame[..super::CONTROL_NONCE_LEN] {
        return None;
    }
    match frame[super::CONTROL_NONCE_LEN] {
        1 => Some(MarkerKind::ShellReady),
        2 => Some(MarkerKind::CommandStarted),
        _ => None,
    }
}

/// Why recording what a marker frame reports failed outright, rather than
/// the frame simply being rejected.
#[derive(Debug, thiserror::Error)]
pub(crate) enum AcceptMarkerError {
    /// The launched shell's identity could not be recorded.
    #[error(transparent)]
    ShellIdentity(#[from] WriteShellIdentityError),
    /// A lifecycle frame could not be appended.
    #[error(transparent)]
    Lifecycle(#[from] WriteLifecycleError),
    /// Waiting for the queued command to be released timed out or was
    /// cancelled.
    #[error(transparent)]
    Signal(#[from] WaitForSignalError),
}

/// What accepting a marker frame did to the control loop's phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AcceptOutcome {
    /// The frame's kind did not fit the phase the control loop is in.
    Rejected,
    /// The control loop is now in this phase.
    Advanced(ControlPhase),
}

/// `LauncherControl.accept`: records what `kind` reports about the launched
/// shell, and decides whether the control loop's phase advances.
///
/// # Errors
///
/// Returns [`AcceptMarkerError`] when recording the marker's effect failed.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn accept_marker(
    seams: &FileSeams<'_>,
    clock: &dyn Clock,
    environment: &dyn Environment,
    config: &LauncherConfig,
    child_pid: i32,
    phase: ControlPhase,
    kind: MarkerKind,
    cancelled: &CancelToken,
) -> Result<AcceptOutcome, AcceptMarkerError> {
    match kind {
        MarkerKind::ShellReady => {
            if phase != ControlPhase::AwaitingShell {
                return Ok(AcceptOutcome::Rejected);
            }
            let _ = seams.files.remove(Path::new(&config.bootstrap_path)).await;
            write_shell_identity(seams, Path::new(&config.shell_identity_path), child_pid).await?;
            write_lifecycle(
                seams,
                Path::new(&config.lifecycle_path),
                LifecycleKind::ShellReady,
                pid_value(child_pid),
            )
            .await?;
            Ok(AcceptOutcome::Advanced(ControlPhase::ShellReady))
        }
        MarkerKind::CommandStarted => {
            let Some(command_path) = &config.command_path else {
                return Ok(AcceptOutcome::Rejected);
            };
            if phase != ControlPhase::ShellReady {
                return Ok(AcceptOutcome::Rejected);
            }
            let _ = seams.files.remove(Path::new(command_path)).await;
            write_lifecycle(
                seams,
                Path::new(&config.lifecycle_path),
                LifecycleKind::CommandStarted,
                pid_value(child_pid),
            )
            .await?;
            let deadline = PeerDeadline::init(super::COMMAND_RELEASE_DEADLINE_MS, clock, environment);
            wait_for_signal_before_deadline(
                seams,
                clock,
                Path::new(&config.command_release_path),
                deadline,
                cancelled,
            )
            .await?;
            Ok(AcceptOutcome::Advanced(ControlPhase::CommandStarted))
        }
    }
}

fn pid_value(pid: i32) -> u32 {
    u32::try_from(pid).unwrap_or_default()
}

/// What handling one already-decoded, already-accepted marker frame means
/// for the control loop: whether to close the connection without replying,
/// or to acknowledge it and say whether the loop is now finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameOutcome {
    /// The frame's nonce or kind did not check out; the connection closes
    /// without a reply.
    Closed,
    /// The frame is acknowledged. The control loop is done once `finished`
    /// is true: a command started, or the shell became ready with no
    /// command queued.
    Acknowledged {
        /// Whether the control loop has nothing further to wait for.
        finished: bool,
    },
}

/// `LauncherControl.handleStream`, minus the socket read that produces
/// `frame` and the one-byte acknowledgement write `Acknowledged` asks the
/// caller to make.
///
/// # Errors
///
/// Returns [`AcceptMarkerError`] when a frame that passed its nonce and kind
/// check could not be recorded.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_marker_frame(
    seams: &FileSeams<'_>,
    clock: &dyn Clock,
    environment: &dyn Environment,
    config: &LauncherConfig,
    child_pid: i32,
    phase: &mut ControlPhase,
    frame: &[u8; super::MARKER_FRAME_LEN],
    cancelled: &CancelToken,
) -> Result<FrameOutcome, AcceptMarkerError> {
    let Some(kind) = decode_marker_frame(frame, &config.control_nonce) else {
        return Ok(FrameOutcome::Closed);
    };
    match accept_marker(seams, clock, environment, config, child_pid, *phase, kind, cancelled).await? {
        AcceptOutcome::Rejected => Ok(FrameOutcome::Closed),
        AcceptOutcome::Advanced(next_phase) => {
            *phase = next_phase;
            let finished = *phase == ControlPhase::CommandStarted
                || (*phase == ControlPhase::ShellReady && config.command_path.is_none());
            Ok(FrameOutcome::Acknowledged { finished })
        }
    }
}

#[cfg(test)]
mod tests;
