//! Telling whether the runtime still owns a tmux namespace, and cleaning up the
//! on-disk and socket evidence when it does not.
//!
//! # A correction to this crate's own tmux module doc comment
//!
//! `tmux.rs`'s module doc comment states that `ownedSessionPresent`,
//! `privateSocketExists`, `cleanupPrivateSocket`, `cleanupSocketIfUnused`,
//! `cleanupSocketIfUnusedChecked`, `requireSessionAbsent`,
//! `requireOwnedNamespaceAbsent` and `waitForOwnedNamespaceAbsent` are
//! "BLOCKED" because `trogonai_harness_host`'s private-state seam allegedly cannot tell a
//! private socket apart from a symlink or a device node, and is "shaped for
//! walking a directory it already has open by leaf name, not for statting a
//! path assembled elsewhere."

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_host::clock::Timer;
use trogonai_harness_host::fs::{FileSystem, FsError};
use trogonai_harness_host::private_listener::{PrivateListenerError, PrivateListeners};
use trogonai_harness_host::private_root::{PrivateRoots, PrivateStateError};
use trogonai_harness_host::private_state::{FileKind, HostFailureError, LeafName, Mode};
use trogonai_harness_host::process::ProcessSpawn;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{Clock, Environment};

use super::{
    AuthenticatedProcessIdentity, InvalidTmuxBackendIdentityError, LoadOwnedManifestError, OwnerEvidence, Paths,
    RequireSavedPaneProcessAbsentError, SessionExistsError, TmuxCleanupIncompleteError, TmuxCommandError,
    TmuxProbeError, TmuxRecoveryReplacedError, ValidateNamespaceError, ValidateOwnedPaneError, cleanup_files_checked,
    load_owned_manifest, log_cleanup_failure, probe, require_saved_pane_process_absent, run_tmux, run_tmux_no_output,
    session_exists, validate_namespace, validate_owned_pane,
};

/// Splits an assembled socket path into the parent directory a
/// [`PrivateRoots`] can open and the leaf name within it.
fn split_socket_path(socket: &str) -> Option<(&Path, LeafName)> {
    let path = Path::new(socket);
    let parent = path.parent()?;
    let name = path.file_name().and_then(std::ffi::OsStr::to_str)?;
    let leaf = LeafName::new(name).ok()?;
    Some((parent, leaf))
}

/// The tmux socket exists, but not as the runtime's own private, owner-only unix
/// socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the tmux socket is not trogonai's own private, owner-only unix socket")]
pub struct PrivateTmuxEndpointRequiredError;

/// Why [`private_socket_exists`] could not answer.
#[derive(Debug, thiserror::Error)]
pub enum PrivateSocketExistsError {
    /// The socket path has no parent directory a private root can open.
    #[error("the tmux socket path has no parent directory to open")]
    Unsupported,
    /// The socket's parent directory could not be opened.
    #[error(transparent)]
    Root(#[from] PrivateStateError),
    /// The socket entry itself could not be inspected.
    #[error(transparent)]
    Host(#[from] HostFailureError),
    /// Something is there, but it is not the runtime's own private socket.
    #[error(transparent)]
    WrongKind(#[from] PrivateTmuxEndpointRequiredError),
}

/// `privateSocketExists`: whether the tmux socket exists as the runtime's own
/// private, owner-only unix socket.
///
/// `PrivateRoots::open_dir` only opens a directory it is handed, so the socket path is split
/// into its parent directory and leaf name first, the same split `crate::host`'s
/// `open_runtime_transport_dir` performs, and `FileKind::Socket` is what tells a socket apart
/// from everything else `PrivateDirHandle::stat_child` might report.
pub(crate) async fn private_socket_exists(
    roots: &dyn PrivateRoots,
    socket: &str,
) -> Result<bool, PrivateSocketExistsError> {
    let (parent, leaf) = split_socket_path(socket).ok_or(PrivateSocketExistsError::Unsupported)?;
    let dir = match roots.open_dir(parent) {
        Ok(dir) => dir,
        Err(PrivateStateError::Host(HostFailureError::NotFound)) => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let Some(stat) = dir.stat_child(&leaf).await? else {
        return Ok(false);
    };
    if stat.kind != FileKind::Socket || stat.mode.bits() & 0o777 != Mode::PRIVATE_FILE.bits() {
        return Err(PrivateTmuxEndpointRequiredError.into());
    }
    Ok(true)
}

/// Clones an [`OwnerEvidence`] by cloning its payload.
///
/// `OwnerEvidence` itself is not `Clone` (its home, `manifest.rs`, is out of
/// scope for this change), but both of its payload types are. Cleanup here
/// needs to hand the same evidence to more than one call, most visibly
/// [`wait_for_owned_namespace_absent`]'s retry loop, which re-checks the same
/// evidence on every poll.
fn clone_owner_evidence(evidence: &OwnerEvidence) -> OwnerEvidence {
    match evidence {
        OwnerEvidence::Manifest(manifest) => OwnerEvidence::Manifest(manifest.clone()),
        OwnerEvidence::ProcessIdentity(identity) => OwnerEvidence::ProcessIdentity(identity.clone()),
    }
}

/// `cleanupPrivateSocket`: removes the tmux socket, but only if it is still
/// The runtime's own private socket, and tolerates any failure doing so.
async fn cleanup_private_socket(roots: &dyn PrivateRoots, socket: &str) {
    if !private_socket_exists(roots, socket).await.unwrap_or(false) {
        return;
    }
    if let Some((parent, leaf)) = split_socket_path(socket)
        && let Ok(dir) = roots.open_dir(parent)
    {
        let _ = dir.remove_child(&leaf).await;
    }
}

/// Why [`delete_socket_tolerating_missing`] could not delete the tmux
/// socket.
#[derive(Debug, thiserror::Error)]
pub enum PrivateSocketDeleteError {
    /// The socket path has no parent directory a private root can open.
    #[error("the tmux socket path has no parent directory to open")]
    Unsupported,
    /// The socket's parent directory could not be opened.
    #[error(transparent)]
    Root(#[from] PrivateStateError),
    /// The socket could not be removed.
    #[error(transparent)]
    Host(#[from] HostFailureError),
}

/// Deletes the tmux socket, tolerating it already being gone.
///
/// `std.Io.Dir.deleteFileAbsolute(io, socket) catch |err| switch (err) {
/// error.FileNotFound => {}, else => return err }`, duplicated at both of
/// its call sites in `cleanupSocketIfUnusedChecked`.
async fn delete_socket_tolerating_missing(
    roots: &dyn PrivateRoots,
    socket: &str,
) -> Result<(), PrivateSocketDeleteError> {
    let (parent, leaf) = split_socket_path(socket).ok_or(PrivateSocketDeleteError::Unsupported)?;
    let dir = match roots.open_dir(parent) {
        Ok(dir) => dir,
        Err(PrivateStateError::Host(HostFailureError::NotFound)) => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    match dir.remove_child(&leaf).await {
        Ok(()) | Err(HostFailureError::NotFound) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Whether `byte` is one `tmux`'s own output gets trimmed of.
///
/// Duplicated from `tmux.rs`'s own private `trim_tmux_output`, which is not
/// reachable from here. `std.mem.trim(u8, x, " \t\r\n")` is a byte set, not
/// `str::trim`'s Unicode whitespace, so the trim here matches it byte for
/// byte.
fn trim_tmux_output(bytes: &[u8]) -> &[u8] {
    fn is_trim_byte(byte: u8) -> bool {
        matches!(byte, b' ' | b'\t' | b'\r' | b'\n')
    }
    let Some(start) = bytes.iter().position(|&byte| !is_trim_byte(byte)) else {
        return &[];
    };
    let end = bytes
        .iter()
        .rposition(|&byte| !is_trim_byte(byte))
        .map_or(start, |index| index + 1);
    &bytes[start..end]
}

/// `cleanupSocketIfUnused`: best-effort. If `tmux list-sessions` cannot be
/// run against the socket at all, tries to remove it as the runtime's own private
/// socket; otherwise leaves it alone, since a session or another owner's
/// socket is still there.
pub(crate) async fn cleanup_socket_if_unused(processes: &dyn ProcessSpawn, roots: &dyn PrivateRoots, socket: &str) {
    if run_tmux(processes, socket, &["list-sessions"]).await.is_err() {
        cleanup_private_socket(roots, socket).await;
    }
}

/// Why [`cleanup_socket_if_unused_checked`] could not confirm the tmux
/// socket was cleaned up.
#[derive(Debug, thiserror::Error)]
pub enum CleanupSocketIfUnusedError {
    /// The socket could not be inspected.
    #[error(transparent)]
    Exists(#[from] PrivateSocketExistsError),
    /// `tmux list-sessions` failed for a reason other than the socket having
    /// no listener behind it.
    #[error(transparent)]
    Command(#[from] TmuxCommandError),
    /// Whether anything still listens on the socket could not be
    /// established.
    #[error(transparent)]
    Listener(#[from] PrivateListenerError),
    /// The socket could not be deleted.
    #[error(transparent)]
    Delete(#[from] PrivateSocketDeleteError),
}

/// `cleanupSocketIfUnusedChecked`: removes the tmux socket once nothing is
/// using it, reporting whatever kept that from being confirmed.
pub(crate) async fn cleanup_socket_if_unused_checked(
    processes: &dyn ProcessSpawn,
    listeners: &dyn PrivateListeners,
    roots: &dyn PrivateRoots,
    socket: &str,
) -> Result<(), CleanupSocketIfUnusedError> {
    if !private_socket_exists(roots, socket).await? {
        return Ok(());
    }
    let remaining = match run_tmux(processes, socket, &["list-sessions"]).await {
        Ok(remaining) => remaining,
        Err(error) => {
            if !private_socket_exists(roots, socket).await? {
                return Ok(());
            }
            if let TmuxCommandError::Failed(_) = error
                && !listeners.is_listening(Path::new(socket)).await?
            {
                delete_socket_tolerating_missing(roots, socket).await?;
                return Ok(());
            }
            return Err(error.into());
        }
    };
    if !trim_tmux_output(&remaining).is_empty() {
        return Ok(());
    }
    delete_socket_tolerating_missing(roots, socket).await?;
    Ok(())
}

/// Why [`owned_session_present`] could not tell whether an owned session is
/// present.
#[derive(Debug, thiserror::Error)]
pub enum OwnedSessionPresentError {
    /// The socket could not be inspected.
    #[error(transparent)]
    Exists(#[from] PrivateSocketExistsError),
    /// A session is there, but under a namespace or identity the runtime did not set.
    #[error(transparent)]
    Replaced(#[from] TmuxRecoveryReplacedError),
    /// The namespace could not be validated for a reason other than being
    /// foreign or mismatched.
    #[error(transparent)]
    Namespace(#[from] ValidateNamespaceError),
    /// Whether any session at all exists on the socket could not be
    /// established.
    #[error(transparent)]
    SessionExists(#[from] SessionExistsError),
}

/// `ownedSessionPresent`: whether the tmux socket holds a session the runtime still
/// owns.
pub(crate) async fn owned_session_present(
    processes: &dyn ProcessSpawn,
    roots: &dyn PrivateRoots,
    paths: &Paths,
    backend_identity: &str,
) -> Result<bool, OwnedSessionPresentError> {
    if !private_socket_exists(roots, &paths.socket).await? {
        return Ok(false);
    }
    match validate_namespace(processes, paths, backend_identity).await {
        Ok(()) => Ok(true),
        Err(ValidateNamespaceError::Foreign(_) | ValidateNamespaceError::IdentityMismatch(_)) => {
            Err(TmuxRecoveryReplacedError.into())
        }
        Err(error @ ValidateNamespaceError::Command(TmuxCommandError::Failed(_))) => {
            if !session_exists(processes, paths).await? {
                return Ok(false);
            }
            Err(error.into())
        }
        Err(error) => Err(error.into()),
    }
}

/// Why [`require_session_absent`] found a session still present.
#[derive(Debug, thiserror::Error)]
pub enum RequireSessionAbsentError {
    /// The socket could not be inspected.
    #[error(transparent)]
    Exists(#[from] PrivateSocketExistsError),
    /// Whether a session exists on the socket could not be established.
    #[error(transparent)]
    SessionExists(#[from] SessionExistsError),
    /// A session is still there.
    #[error(transparent)]
    Incomplete(#[from] TmuxCleanupIncompleteError),
}

/// `requireSessionAbsent`: fails if a tmux session is still reachable on the
/// socket.
pub(crate) async fn require_session_absent(
    processes: &dyn ProcessSpawn,
    roots: &dyn PrivateRoots,
    paths: &Paths,
) -> Result<(), RequireSessionAbsentError> {
    if !private_socket_exists(roots, &paths.socket).await? {
        return Ok(());
    }
    if session_exists(processes, paths).await? {
        return Err(TmuxCleanupIncompleteError.into());
    }
    Ok(())
}

/// The seams [`cleanup_owned_namespace_with_evidence`] and
/// [`cleanup_owned_namespace_checked`] need, bundled so neither grows an
/// unwieldy argument list.
pub(crate) struct NamespaceSeams<'a> {
    /// Removes the manifest and every other cleanup artifact.
    pub(crate) files: &'a dyn FileSystem,
    /// Runs the `tmux` invocations cleanup makes.
    pub(crate) processes: &'a dyn ProcessSpawn,
    /// Confirms the saved pane's owning process is really gone.
    pub(crate) background_processes: &'a dyn BackgroundProcesses,
    /// Opens the tmux socket's parent directory to stat or remove it.
    pub(crate) roots: &'a dyn PrivateRoots,
    /// Asks whether anything still listens on the tmux socket.
    pub(crate) listeners: &'a dyn PrivateListeners,
    /// Reads monotonic time for the cleanup-settle deadline.
    pub(crate) clock: &'a dyn Clock,
    /// Waits between polls, without blocking a real thread.
    pub(crate) timer: &'a dyn Timer,
    /// Reads the close-cleanup failure injection variable.
    pub(crate) environment: &'a dyn Environment,
    /// Records which cleanup stage failed, and why.
    pub(crate) tracer: &'a Arc<Tracer>,
}

impl<'a> NamespaceSeams<'a> {
    /// The narrower bundle [`require_owned_namespace_absent`] and
    /// [`wait_for_owned_namespace_absent`] take.
    fn absence_seams(&self) -> AbsenceSeams<'a> {
        AbsenceSeams {
            processes: self.processes,
            background_processes: self.background_processes,
            roots: self.roots,
            clock: self.clock,
            timer: self.timer,
        }
    }
}

/// The seams [`require_owned_namespace_absent`] and
/// [`wait_for_owned_namespace_absent`] need: no filesystem, listener,
/// environment or tracer access, since neither logs or touches artifacts.
pub(crate) struct AbsenceSeams<'a> {
    /// Runs the `tmux` invocations absence-checking makes.
    pub(crate) processes: &'a dyn ProcessSpawn,
    /// Confirms the saved pane's owning process is really gone.
    pub(crate) background_processes: &'a dyn BackgroundProcesses,
    /// Opens the tmux socket's parent directory to stat it.
    pub(crate) roots: &'a dyn PrivateRoots,
    /// Reads monotonic time for the cleanup-settle deadline.
    pub(crate) clock: &'a dyn Clock,
    /// Waits between polls, without blocking a real thread.
    pub(crate) timer: &'a dyn Timer,
}

/// Why [`require_owned_namespace_absent`] found the runtime's ownership evidence
/// still standing.
#[derive(Debug, thiserror::Error)]
pub enum RequireOwnedNamespaceAbsentError {
    /// A tmux session is still reachable on the socket.
    #[error(transparent)]
    Session(#[from] RequireSessionAbsentError),
    /// The saved pane's owning process is still running.
    #[error(transparent)]
    Process(#[from] RequireSavedPaneProcessAbsentError),
}

/// `requireOwnedNamespaceAbsent`: fails unless both the session and the
/// saved pane's owning process are gone.
pub(crate) async fn require_owned_namespace_absent(
    seams: &AbsenceSeams<'_>,
    paths: &Paths,
    evidence: OwnerEvidence,
) -> Result<(), RequireOwnedNamespaceAbsentError> {
    require_session_absent(seams.processes, seams.roots, paths).await?;
    require_saved_pane_process_absent(seams.background_processes, evidence)?;
    Ok(())
}

/// Monotonic milliseconds elapsed on `clock`.
///
/// Duplicated from `deadline.rs`'s own private `monotonic_millis`, which is
/// not reachable from here.
fn monotonic_millis(clock: &dyn Clock) -> i64 {
    i64::try_from(clock.elapsed().as_millis()).unwrap_or(i64::MAX)
}

/// `waitForOwnedNamespaceAbsent`: polls [`require_owned_namespace_absent`]
/// until it succeeds or [`super::CLEANUP_SETTLE_DEADLINE_MS`] passes.
pub(crate) async fn wait_for_owned_namespace_absent(
    seams: &AbsenceSeams<'_>,
    paths: &Paths,
    evidence: OwnerEvidence,
) -> Result<(), RequireOwnedNamespaceAbsentError> {
    let started_at = monotonic_millis(seams.clock);
    loop {
        match require_owned_namespace_absent(seams, paths, clone_owner_evidence(&evidence)).await {
            Ok(()) => return Ok(()),
            Err(
                error @ (RequireOwnedNamespaceAbsentError::Session(RequireSessionAbsentError::Incomplete(_))
                | RequireOwnedNamespaceAbsentError::Process(RequireSavedPaneProcessAbsentError::Incomplete(_))),
            ) => {
                if monotonic_millis(seams.clock) - started_at >= super::CLEANUP_SETTLE_DEADLINE_MS {
                    return Err(error);
                }
                seams.timer.sleep(Duration::from_nanos(super::POLL_NS)).await;
            }
            Err(error) => return Err(error),
        }
    }
}

use crate::tmux_session::constants::FAIL_TMUX_CLOSE_CLEANUP_VAR;

/// [`FAIL_TMUX_CLOSE_CLEANUP_VAR`] was set, so cleanup stopped short of
/// killing the tmux session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("tmux close cleanup failure was injected for a test")]
pub struct InjectedTmuxCloseCleanupFailureError;

/// Why [`cleanup_owned_namespace_with_evidence`] could not finish cleaning
/// up.
#[derive(Debug, thiserror::Error)]
pub enum CleanupOwnedNamespaceWithEvidenceError {
    /// Whether an owned session is present could not be established.
    #[error(transparent)]
    Ownership(#[from] OwnedSessionPresentError),
    /// The pane behind the present session could not be validated.
    #[error(transparent)]
    Pane(#[from] ValidateOwnedPaneError),
    /// [`FAIL_TMUX_CLOSE_CLEANUP_VAR`] was set.
    #[error(transparent)]
    Injected(#[from] InjectedTmuxCloseCleanupFailureError),
    /// `kill-session` failed, and the session still would not go away.
    #[error(transparent)]
    Kill(#[from] TmuxCommandError),
    /// The session, or the saved pane's owning process, would not go away.
    #[error(transparent)]
    Absence(#[from] RequireOwnedNamespaceAbsentError),
    /// A cleanup artifact could not be removed.
    #[error(transparent)]
    Artifacts(#[from] FsError),
    /// The tmux socket could not be confirmed cleaned up.
    #[error(transparent)]
    Socket(#[from] CleanupSocketIfUnusedError),
}

/// `cleanupOwnedNamespaceWithEvidence`: the checked cleanup orchestrator. Kills the owned
/// session if one is present, waits for both the session and the saved pane's owning process to
/// be gone, then removes every cleanup artifact and the tmux socket.
///
/// `diagnostics.rs`'s own doc comment on [`log_cleanup_failure`] names only
/// four of these six stages (`"kill"`, `"absence"`, `"artifacts"`,
/// `"socket"`), omitting `"ownership"` and `"pane"`. That doc comment is out
/// of scope for this change; the discrepancy is recorded here since this is
/// the function that actually calls it with all six.
pub(crate) async fn cleanup_owned_namespace_with_evidence(
    seams: &NamespaceSeams<'_>,
    paths: &Paths,
    backend_identity: &str,
    evidence: OwnerEvidence,
) -> Result<(), CleanupOwnedNamespaceWithEvidenceError> {
    let session_present = match owned_session_present(seams.processes, seams.roots, paths, backend_identity).await {
        Ok(present) => present,
        Err(error) => {
            log_cleanup_failure(seams.tracer, backend_identity, "ownership", &error);
            return Err(error.into());
        }
    };
    let absence_seams = seams.absence_seams();
    if session_present {
        if let Err(error) = validate_owned_pane(
            seams.processes,
            seams.background_processes,
            paths,
            clone_owner_evidence(&evidence),
        )
        .await
        {
            log_cleanup_failure(seams.tracer, backend_identity, "pane", &error);
            return Err(error.into());
        }
        if seams.environment.var(FAIL_TMUX_CLOSE_CLEANUP_VAR).is_some() {
            return Err(InjectedTmuxCloseCleanupFailureError.into());
        }
        if let Err(kill_error) = run_tmux_no_output(
            seams.processes,
            &paths.socket,
            &["kill-session", "-t", &paths.session_name],
        )
        .await
        {
            match wait_for_owned_namespace_absent(&absence_seams, paths, clone_owner_evidence(&evidence)).await {
                Ok(()) => {}
                Err(
                    RequireOwnedNamespaceAbsentError::Session(RequireSessionAbsentError::Incomplete(_))
                    | RequireOwnedNamespaceAbsentError::Process(RequireSavedPaneProcessAbsentError::Incomplete(_)),
                ) => {
                    log_cleanup_failure(seams.tracer, backend_identity, "kill", &kill_error);
                    return Err(kill_error.into());
                }
                Err(absence_error) => {
                    log_cleanup_failure(seams.tracer, backend_identity, "absence", &absence_error);
                    return Err(absence_error.into());
                }
            }
        }
        if let Err(error) = wait_for_owned_namespace_absent(&absence_seams, paths, evidence).await {
            log_cleanup_failure(seams.tracer, backend_identity, "absence", &error);
            return Err(error.into());
        }
    } else if let Err(error) = wait_for_owned_namespace_absent(&absence_seams, paths, evidence).await {
        log_cleanup_failure(seams.tracer, backend_identity, "absence", &error);
        return Err(error.into());
    }

    if let Err(error) = cleanup_files_checked(seams.files, paths).await {
        log_cleanup_failure(seams.tracer, backend_identity, "artifacts", &error);
        return Err(error.into());
    }
    if let Err(error) =
        cleanup_socket_if_unused_checked(seams.processes, seams.listeners, seams.roots, &paths.socket).await
    {
        log_cleanup_failure(seams.tracer, backend_identity, "socket", &error);
        return Err(error.into());
    }
    Ok(())
}

/// Neither a manifest nor a live process identity names what the runtime should
/// clean up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("no manifest and no live process identity name what trogonai should clean up")]
pub struct TmuxRecoveryManifestMissingError;

/// Why [`cleanup_owned_namespace_checked`] could not clean up.
#[derive(Debug, thiserror::Error)]
pub enum CleanupOwnedNamespaceCheckedError {
    /// `backend_identity` is not well-formed.
    #[error(transparent)]
    Paths(#[from] InvalidTmuxBackendIdentityError),
    /// The manifest exists but could not be loaded, or names a different
    /// backend or session.
    #[error(transparent)]
    Load(#[from] LoadOwnedManifestError),
    /// Neither a manifest nor a live process identity is available.
    #[error(transparent)]
    Missing(#[from] TmuxRecoveryManifestMissingError),
    /// The tmux socket could not be inspected.
    #[error(transparent)]
    Exists(#[from] PrivateSocketExistsError),
    /// `tmux` is not usable.
    #[error(transparent)]
    Probe(#[from] TmuxProbeError),
    /// Cleanup itself failed.
    #[error(transparent)]
    Cleanup(#[from] CleanupOwnedNamespaceWithEvidenceError),
}

/// `cleanupOwnedNamespaceChecked`: cleans up a tmux backend's namespace from
/// its saved manifest, or from a live process identity when no manifest was
/// ever recorded.
pub(crate) async fn cleanup_owned_namespace_checked(
    seams: &NamespaceSeams<'_>,
    durable_root: &str,
    transport_root: &str,
    backend_identity: &str,
    authenticated_process_identity: Option<AuthenticatedProcessIdentity>,
) -> Result<(), CleanupOwnedNamespaceCheckedError> {
    let paths = Paths::init(durable_root, transport_root, backend_identity)?;
    let manifest = match load_owned_manifest(seams.files, &paths, backend_identity).await {
        Ok(manifest) => Some(manifest),
        Err(LoadOwnedManifestError::Missing) => None,
        Err(error) => return Err(error.into()),
    };
    let evidence = match (manifest, authenticated_process_identity) {
        (Some(manifest), _) => OwnerEvidence::Manifest(manifest),
        (None, Some(identity)) => OwnerEvidence::ProcessIdentity(identity),
        (None, None) => return Err(TmuxRecoveryManifestMissingError.into()),
    };
    if private_socket_exists(seams.roots, &paths.socket).await? {
        probe(seams.processes).await?;
    }
    cleanup_owned_namespace_with_evidence(seams, &paths, backend_identity, evidence).await?;
    Ok(())
}

#[cfg(test)]
mod tests;
