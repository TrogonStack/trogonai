//! Running `tmux` itself: probing it, and reading and validating what it
//! reports about a namespace, a session and a pane.

use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_host::process::{Command, ExitStatus, ProcessError, ProcessOutput, ProcessSpawn};
use trogonai_harness_types::process_token::{ProcessInstanceToken, TokenMatch};

use super::{MalformedTmuxPaneError, OwnerEvidence, PANE_STATUS_FORMAT, Pane, Paths, parse_pane, parse_version};

/// `tmux` is not installed, or did not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("tmux is not available")]
pub struct TmuxUnavailableError;

/// `tmux` ran, but is older than the runtime supports, or its version could not be
/// read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("tmux is older than the version trogonai supports")]
pub struct TmuxIncompatibleError;

/// Why `tmux` could not be confirmed usable.
#[derive(Debug, thiserror::Error)]
pub enum TmuxProbeError {
    /// `tmux -V` did not run at all.
    #[error(transparent)]
    Unavailable(#[from] TmuxUnavailableError),
    /// `tmux` ran, but its version is too old or unreadable.
    #[error(transparent)]
    Incompatible(#[from] TmuxIncompatibleError),
    /// Something else kept `tmux -V` from completing.
    #[error(transparent)]
    Process(#[from] ProcessError),
}

/// Confirms `tmux` is installed and at least [`super::MINIMUM_TMUX_MAJOR`].
/// [`super::MINIMUM_TMUX_MINOR`].
pub(crate) async fn probe(processes: &dyn ProcessSpawn) -> Result<(), TmuxProbeError> {
    let output = match processes.run(Command::new("tmux").arg("-V")).await {
        Ok(output) => output,
        Err(ProcessError::NotFound(_)) => return Err(TmuxUnavailableError.into()),
        Err(other) => return Err(other.into()),
    };
    if !output.status.is_success() {
        return Err(TmuxUnavailableError.into());
    }
    let stdout = std::str::from_utf8(&output.stdout).map_err(|_| TmuxIncompatibleError)?;
    let version = parse_version(stdout).ok_or(TmuxIncompatibleError)?;
    if !version.meets_minimum() {
        return Err(TmuxIncompatibleError.into());
    }
    Ok(())
}

/// `tmux` ran and exited, but not with success.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the tmux command failed")]
pub struct TmuxCommandFailedError;

/// Why one `tmux` invocation, run through the control socket, did not
/// produce output.
#[derive(Debug, thiserror::Error)]
pub enum TmuxCommandError {
    /// `tmux` is not installed, or did not run.
    #[error(transparent)]
    Unavailable(#[from] TmuxUnavailableError),
    /// `tmux` ran and exited, but not with success.
    #[error(transparent)]
    Failed(#[from] TmuxCommandFailedError),
    /// Something else kept the command from completing.
    #[error(transparent)]
    Process(#[from] ProcessError),
}

async fn execute(processes: &dyn ProcessSpawn, socket: &str, args: &[&str]) -> Result<ProcessOutput, TmuxCommandError> {
    let mut command = Command::new("tmux").arg("-S").arg(socket).arg("-f").arg("/dev/null");
    for &arg in args {
        command = command.arg(arg);
    }
    processes.run(command).await.map_err(|err| match err {
        ProcessError::NotFound(_) => TmuxUnavailableError.into(),
        other => TmuxCommandError::from(other),
    })
}

/// Runs `tmux` on `socket` with `args`, returning its stdout.
pub(crate) async fn run_tmux(
    processes: &dyn ProcessSpawn,
    socket: &str,
    args: &[&str],
) -> Result<Vec<u8>, TmuxCommandError> {
    let output = execute(processes, socket, args).await?;
    if !output.status.is_success() {
        return Err(TmuxCommandFailedError.into());
    }
    Ok(output.stdout)
}

/// Runs `tmux` on `socket` with `args`, discarding its stdout.
pub(crate) async fn run_tmux_no_output(
    processes: &dyn ProcessSpawn,
    socket: &str,
    args: &[&str],
) -> Result<(), TmuxCommandError> {
    run_tmux(processes, socket, args).await.map(|_| ())
}

/// Runs `tmux kill-session` on `socket`, discarding any failure.
pub(crate) async fn kill_session_at(processes: &dyn ProcessSpawn, socket: &str, session_name: &str) {
    let _ = run_tmux_no_output(processes, socket, &["kill-session", "-t", session_name]).await;
}

fn trim_tmux_output(bytes: &[u8]) -> &[u8] {
    let is_trimmed = |byte: &u8| matches!(byte, b' ' | b'\t' | b'\r' | b'\n');
    let start = bytes.iter().position(|byte| !is_trimmed(byte)).unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !is_trimmed(byte))
        .map_or(start, |index| index + 1);
    &bytes[start..end]
}

/// The session's namespace option is set, and not to the runtime's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the tmux session belongs to a namespace trogonai does not own")]
pub struct ForeignTmuxNamespaceError;

/// Why a tmux session could not be confirmed to belong to the runtime's namespace.
#[derive(Debug, thiserror::Error)]
pub(crate) enum EnsureNamespaceError {
    /// The session's namespace option is set, and not to the runtime's value.
    #[error(transparent)]
    Foreign(#[from] ForeignTmuxNamespaceError),
    /// Reading the namespace option failed.
    #[error(transparent)]
    Command(#[from] TmuxCommandError),
}

/// Confirms the global namespace option is unset or already the runtime's, ahead of
/// creating a session under it.
pub(crate) async fn ensure_namespace(processes: &dyn ProcessSpawn, paths: &Paths) -> Result<(), EnsureNamespaceError> {
    let existing = match run_tmux(
        processes,
        paths.socket.as_str(),
        &["show-options", "-gqv", super::NAMESPACE_OPTION],
    )
    .await
    {
        Ok(existing) => existing,
        Err(TmuxCommandError::Failed(_)) => return Ok(()),
        Err(other) => return Err(other.into()),
    };
    if trim_tmux_output(&existing) != super::NAMESPACE_VALUE.as_bytes() {
        return Err(ForeignTmuxNamespaceError.into());
    }
    Ok(())
}

/// The session's namespace option is the runtime's, but the backend identity recorded
/// on it is not this backend's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the tmux session belongs to a different backend identity")]
pub struct TmuxIdentityMismatchError;

/// Why a tmux session could not be confirmed as one the runtime owns.
#[derive(Debug, thiserror::Error)]
pub enum ValidateNamespaceError {
    /// The session's namespace option is not the runtime's value.
    #[error(transparent)]
    Foreign(#[from] ForeignTmuxNamespaceError),
    /// The backend identity recorded on the session is not this backend's.
    #[error(transparent)]
    IdentityMismatch(#[from] TmuxIdentityMismatchError),
    /// Reading either option failed.
    #[error(transparent)]
    Command(#[from] TmuxCommandError),
}

/// Confirms the session at `paths.target` is one the runtime owns under
/// `backend_identity`.
pub(crate) async fn validate_namespace(
    processes: &dyn ProcessSpawn,
    paths: &Paths,
    backend_identity: &str,
) -> Result<(), ValidateNamespaceError> {
    let value = run_tmux(
        processes,
        paths.socket.as_str(),
        &["show-options", "-gqv", super::NAMESPACE_OPTION],
    )
    .await?;
    if trim_tmux_output(&value) != super::NAMESPACE_VALUE.as_bytes() {
        return Err(ForeignTmuxNamespaceError.into());
    }
    let identity = run_tmux(
        processes,
        paths.socket.as_str(),
        &[
            "show-options",
            "-qv",
            "-t",
            paths.session_name.as_str(),
            super::NAMESPACE_OPTION,
        ],
    )
    .await?;
    if trim_tmux_output(&identity) != backend_identity.as_bytes() {
        return Err(TmuxIdentityMismatchError.into());
    }
    Ok(())
}

/// Why `tmux has-session` could not be run or read.
#[derive(Debug, thiserror::Error)]
pub enum SessionExistsError {
    /// `tmux` exited some other way than reporting the session present or
    /// absent.
    #[error(transparent)]
    Failed(#[from] TmuxCommandFailedError),
    /// Something else kept the command from completing.
    #[error(transparent)]
    Process(#[from] ProcessError),
}

/// Whether the session at `paths.session_name` exists on `paths.socket`.
pub(crate) async fn session_exists(processes: &dyn ProcessSpawn, paths: &Paths) -> Result<bool, SessionExistsError> {
    let command = Command::new("tmux")
        .arg("-S")
        .arg(paths.socket.as_str())
        .arg("-f")
        .arg("/dev/null")
        .arg("has-session")
        .arg("-t")
        .arg(paths.session_name.as_str());
    let output = processes.run(command).await?;
    match output.status {
        ExitStatus::Code(0) => Ok(true),
        ExitStatus::Code(1) => Ok(false),
        _ => Err(TmuxCommandFailedError.into()),
    }
}

/// Why `tmux display-message`'s reply about the owned pane could not be
/// read.
#[derive(Debug, thiserror::Error)]
pub enum InspectPaneError {
    /// Running the command failed.
    #[error(transparent)]
    Command(#[from] TmuxCommandError),
    /// The reply did not parse as the pane the runtime expects.
    #[error(transparent)]
    Malformed(#[from] MalformedTmuxPaneError),
}

/// Reads and parses the status of the pane at `paths.target`.
pub(crate) async fn inspect_pane(processes: &dyn ProcessSpawn, paths: &Paths) -> Result<Pane, InspectPaneError> {
    let output = run_tmux(
        processes,
        paths.socket.as_str(),
        &["display-message", "-p", "-t", paths.target.as_str(), PANE_STATUS_FORMAT],
    )
    .await?;
    let text = std::str::from_utf8(&output).map_err(|_| MalformedTmuxPaneError)?;
    Ok(parse_pane(paths.session_name.as_str(), text)?)
}

/// What became of the pane a manifest or a live process identity says the runtime
/// owns.
pub(crate) enum OwnedPaneState {
    /// No session remains at all.
    Missing,
    /// The pane is still there. Carries whether it has already exited.
    Present(bool),
}

/// The pane, or the process behind it, is not the one the runtime recorded owning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the tmux pane was replaced by something trogonai does not own")]
pub struct TmuxRecoveryReplacedError;

/// This host cannot say what a recorded process identity refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("this host cannot confirm what trogonai's recorded process identity refers to")]
pub struct TmuxRecoveryIdentityUnavailableError;

/// Why an owned pane could not be validated.
#[derive(Debug, thiserror::Error)]
pub enum ValidateOwnedPaneError {
    /// The pane, or the process behind it, is not the one the runtime recorded
    /// owning.
    #[error(transparent)]
    Replaced(#[from] TmuxRecoveryReplacedError),
    /// This host cannot say what the recorded process identity refers to.
    #[error(transparent)]
    IdentityUnavailable(#[from] TmuxRecoveryIdentityUnavailableError),
    /// Reading the pane failed.
    #[error(transparent)]
    Command(#[from] TmuxCommandError),
    /// The pane's status line did not parse.
    #[error(transparent)]
    Malformed(#[from] MalformedTmuxPaneError),
    /// Confirming the session exists failed.
    #[error(transparent)]
    SessionExists(#[from] SessionExistsError),
}

/// Confirms the pane `evidence` names is still the one the runtime owns, and reports
/// whether it has already exited.
pub(crate) async fn validate_owned_pane(
    processes: &dyn ProcessSpawn,
    background_processes: &dyn BackgroundProcesses,
    paths: &Paths,
    evidence: OwnerEvidence,
) -> Result<OwnedPaneState, ValidateOwnedPaneError> {
    let pane = match inspect_pane(processes, paths).await {
        Ok(pane) => pane,
        Err(InspectPaneError::Command(TmuxCommandError::Failed(_))) => {
            return if session_exists(processes, paths).await? {
                Err(TmuxRecoveryReplacedError.into())
            } else {
                Ok(OwnedPaneState::Missing)
            };
        }
        Err(InspectPaneError::Command(other)) => return Err(other.into()),
        Err(InspectPaneError::Malformed(malformed)) => return Err(malformed.into()),
    };

    if let OwnerEvidence::Manifest(manifest) = &evidence
        && pane.pane_id != manifest.pane_id
    {
        return Err(TmuxRecoveryReplacedError.into());
    }

    let identity = evidence.process_identity();
    if pane.pane_pid != identity.pid {
        return Err(TmuxRecoveryReplacedError.into());
    }

    if !pane.dead {
        let Ok(token) = identity.process_token.parse::<ProcessInstanceToken>() else {
            return Err(TmuxRecoveryReplacedError.into());
        };
        match background_processes.match_token(pane.pane_pid.as_str(), &token) {
            TokenMatch::Matched => {}
            TokenMatch::Missing | TokenMatch::Mismatched => {
                return Err(TmuxRecoveryReplacedError.into());
            }
            TokenMatch::Unavailable => {
                return Err(TmuxRecoveryIdentityUnavailableError.into());
            }
        }
    }

    Ok(OwnedPaneState::Present(pane.dead))
}

/// The saved process is still running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the saved pane's owning process is still running")]
pub struct TmuxCleanupIncompleteError;

/// Why a saved pane's owning process could not be confirmed absent.
#[derive(Debug, thiserror::Error)]
pub enum RequireSavedPaneProcessAbsentError {
    /// The saved process token does not parse, so it cannot be confirmed
    /// gone: treated the same as the pane having been replaced.
    #[error(transparent)]
    Replaced(#[from] TmuxRecoveryReplacedError),
    /// This host cannot say what the recorded process identity refers to.
    #[error(transparent)]
    IdentityUnavailable(#[from] TmuxRecoveryIdentityUnavailableError),
    /// The saved process is still running.
    #[error(transparent)]
    Incomplete(#[from] TmuxCleanupIncompleteError),
}

/// Confirms the process `evidence` names as the saved pane's owner is no
/// longer running.
pub(crate) fn require_saved_pane_process_absent(
    background_processes: &dyn BackgroundProcesses,
    evidence: OwnerEvidence,
) -> Result<(), RequireSavedPaneProcessAbsentError> {
    let identity = evidence.process_identity();
    let Ok(token) = identity.process_token.parse::<ProcessInstanceToken>() else {
        return Err(TmuxRecoveryReplacedError.into());
    };
    match background_processes.match_token(identity.pid.as_str(), &token) {
        TokenMatch::Matched => Err(TmuxCleanupIncompleteError.into()),
        TokenMatch::Missing | TokenMatch::Mismatched => Ok(()),
        TokenMatch::Unavailable => Err(TmuxRecoveryIdentityUnavailableError.into()),
    }
}

#[cfg(test)]
mod tests;
