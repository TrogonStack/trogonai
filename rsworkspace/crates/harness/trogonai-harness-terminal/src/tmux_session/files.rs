//! Filesystem I/O for one tmux backend's own artifacts.

use std::path::Path;
use std::time::Duration;

use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_host::clock::Timer;
use trogonai_harness_host::fs::{FileSystem, FsError};
use trogonai_harness_host::private_file::{PrivateFileError, PrivateFiles};
use trogonai_harness_host::{CancelToken, Clock};

use super::{
    LauncherConfig, LifecycleFrame, LifecycleKind, MalformedTmuxLifecycleError, MalformedTmuxManifestError,
    MalformedTmuxShellIdentityError, ManifestWire, Paths, PeerDeadline, ShellIdentity, ShellIdentityWire,
    TmuxPeerTimeoutError, decode_lifecycle_frames, encode_lifecycle_frame, lifecycle_append_fits,
};

/// The host capabilities one tmux backend's file I/O is built on.
pub(crate) struct FileSeams<'a> {
    /// Ordinary file access: reads, and the metadata probes signal files and
    /// deadline waits use to test for existence.
    pub(crate) files: &'a dyn FileSystem,
    /// Writes an artifact only its own account can read.
    pub(crate) private_files: &'a dyn PrivateFiles,
    /// Captures the process instance token [`write_shell_identity`] records.
    pub(crate) processes: &'a dyn BackgroundProcesses,
    /// Waits between polls of a signal file, without blocking a real thread.
    pub(crate) timer: &'a dyn Timer,
}

/// `writeLauncherConfig`'s size check failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a tmux launcher configuration is too large to write")]
pub(crate) struct TmuxLauncherConfigTooLargeError;

/// Why [`write_launcher_config`] could not write a launcher's configuration.
#[derive(Debug, thiserror::Error)]
pub(crate) enum WriteLauncherConfigError {
    /// The serialized configuration exceeds
    /// [`super::MAX_LAUNCHER_CONFIG_BYTES`].
    #[error(transparent)]
    TooLarge(#[from] TmuxLauncherConfigTooLargeError),
    /// The file itself could not be written.
    #[error(transparent)]
    Write(#[from] PrivateFileError),
}

/// Serializes `config` and writes it to `path`, mode `0600`.
///
/// # Errors
///
/// Returns [`WriteLauncherConfigError::TooLarge`] when the serialized
/// configuration would exceed [`super::MAX_LAUNCHER_CONFIG_BYTES`], and
/// [`WriteLauncherConfigError::Write`] when the file could not be written.
pub(crate) async fn write_launcher_config(
    seams: &FileSeams<'_>,
    path: &Path,
    config: &LauncherConfig,
) -> Result<(), WriteLauncherConfigError> {
    #[expect(clippy::expect_used, reason = "a launcher configuration always serializes")]
    let text = serde_json::to_vec(config).expect("a launcher configuration always serializes");
    if text.len() > super::MAX_LAUNCHER_CONFIG_BYTES {
        return Err(TmuxLauncherConfigTooLargeError.into());
    }
    seams.private_files.write(path, &text).await?;
    Ok(())
}

/// Serializes `manifest` and writes it to `path`, mode `0600`.
///
/// # Errors
///
/// Returns [`PrivateFileError`] when the file could not be written.
pub(crate) async fn write_manifest(
    seams: &FileSeams<'_>,
    path: &Path,
    manifest: &ManifestWire,
) -> Result<(), PrivateFileError> {
    #[expect(clippy::expect_used, reason = "a tmux manifest always serializes")]
    let text = serde_json::to_vec(manifest).expect("a tmux manifest always serializes");
    seams.private_files.write(path, &text).await
}

/// Why [`load_manifest`] could not produce a manifest.
#[derive(Debug, thiserror::Error)]
pub enum LoadManifestError {
    /// The file could not be read.
    #[error(transparent)]
    Io(#[from] FsError),
    /// The file's contents are not valid JSON.
    #[error("the manifest at this path is not valid JSON: {0}")]
    Parse(String),
    /// The parsed manifest failed [`ManifestWire::validated`].
    #[error(transparent)]
    Malformed(#[from] MalformedTmuxManifestError),
}

/// Reads and validates the manifest at `path`.
///
/// # Errors
///
/// Returns [`LoadManifestError::Io`] when the file could not be read,
/// [`LoadManifestError::Parse`] when it is not valid JSON, and
/// [`LoadManifestError::Malformed`] when it fails [`ManifestWire::validated`].
pub(crate) async fn load_manifest(files: &dyn FileSystem, path: &Path) -> Result<ManifestWire, LoadManifestError> {
    let bytes = files.read(path).await?;
    let wire: ManifestWire =
        serde_json::from_slice(&bytes).map_err(|error| LoadManifestError::Parse(error.to_string()))?;
    Ok(wire.validated()?)
}

/// Why [`load_owned_manifest`] could not confirm this backend's own manifest.
#[derive(Debug, thiserror::Error)]
pub enum LoadOwnedManifestError {
    /// No manifest has ever been written for this backend.
    #[error("no manifest has been recorded for this tmux backend yet")]
    Missing,
    /// A manifest exists, but names a different backend or session.
    #[error("the manifest on disk belongs to a different backend or session")]
    Replaced,
    /// The manifest could not be read or parsed at all.
    #[error(transparent)]
    Load(#[from] LoadManifestError),
}

/// Loads the manifest at `paths.manifest` and confirms it still names
/// `backend_identity` and `paths.session_name`.
///
/// # Errors
///
/// Returns [`LoadOwnedManifestError::Missing`] when nothing has been written
/// yet, [`LoadOwnedManifestError::Replaced`] when the manifest on disk names a
/// different backend or session, and [`LoadOwnedManifestError::Load`] for
/// every other failure to read or parse it.
pub(crate) async fn load_owned_manifest(
    files: &dyn FileSystem,
    paths: &Paths,
    backend_identity: &str,
) -> Result<ManifestWire, LoadOwnedManifestError> {
    let manifest = match load_manifest(files, Path::new(&paths.manifest)).await {
        Ok(manifest) => manifest,
        Err(LoadManifestError::Io(FsError::NotFound(_))) => {
            return Err(LoadOwnedManifestError::Missing);
        }
        Err(error) => return Err(LoadOwnedManifestError::Load(error)),
    };
    if manifest.backend_identity != backend_identity || manifest.session_name != paths.session_name {
        return Err(LoadOwnedManifestError::Replaced);
    }
    Ok(manifest)
}

/// `writeLifecycle`'s size check failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a tmux lifecycle history is too large to append to")]
pub struct TmuxLifecycleTooLargeError;

/// The name [`TmuxLifecycleTooLargeError`] had before every error type ended in `Error`.
pub type TmuxLifecycleTooLarge = TmuxLifecycleTooLargeError;

/// Why [`write_lifecycle`] could not append a frame.
#[derive(Debug, thiserror::Error)]
pub enum WriteLifecycleError {
    /// The existing history could not be read.
    #[error(transparent)]
    Read(#[from] FsError),
    /// Appending the frame would exceed [`super::MAX_LIFECYCLE_BYTES`].
    #[error(transparent)]
    TooLarge(#[from] TmuxLifecycleTooLargeError),
    /// The new history could not be written.
    #[error(transparent)]
    Write(#[from] PrivateFileError),
}

/// Appends one lifecycle frame to `path`, creating the file mode `0600` if it
/// is not there yet.
///
/// # Errors
///
/// Returns [`WriteLifecycleError::Read`] when the existing history could not
/// be read, [`WriteLifecycleError::TooLarge`] when the append would exceed
/// [`super::MAX_LIFECYCLE_BYTES`], and [`WriteLifecycleError::Write`] when the
/// result could not be written back.
pub(crate) async fn write_lifecycle(
    seams: &FileSeams<'_>,
    path: &Path,
    kind: LifecycleKind,
    value: u32,
) -> Result<(), WriteLifecycleError> {
    let mut bytes = match seams.files.read(path).await {
        Ok(bytes) => bytes,
        Err(FsError::NotFound(_)) => Vec::new(),
        Err(error) => return Err(error.into()),
    };
    if !lifecycle_append_fits(bytes.len()) {
        return Err(TmuxLifecycleTooLargeError.into());
    }
    bytes.extend_from_slice(&encode_lifecycle_frame(kind, value));
    seams.private_files.write(path, &bytes).await?;
    Ok(())
}

/// Captures `pid`'s process instance token and writes the shell's identity to
/// `path`, mode `0600`.
///
/// # Errors
///
/// Returns [`trogonai_harness_host::background_process::BackgroundProcessError`] when the
/// token could not be captured, and [`PrivateFileError`] when the file could
/// not be written.
pub(crate) async fn write_shell_identity(
    seams: &FileSeams<'_>,
    path: &Path,
    pid: i32,
) -> Result<(), WriteShellIdentityError> {
    let pid_text = pid.to_string();
    let token = seams.processes.capture_token(&pid_text)?;
    let wire = ShellIdentityWire {
        pid: u32::try_from(pid).unwrap_or_default(),
        process_token: token.to_string(),
    };
    #[expect(clippy::expect_used, reason = "a shell identity always serializes")]
    let text = serde_json::to_vec(&wire).expect("a shell identity always serializes");
    seams.private_files.write(path, &text).await?;
    Ok(())
}

/// Why [`write_shell_identity`] could not record a launched shell's identity.
#[derive(Debug, thiserror::Error)]
pub(crate) enum WriteShellIdentityError {
    /// The process instance token could not be captured.
    #[error(transparent)]
    Capture(#[from] trogonai_harness_host::background_process::BackgroundProcessError),
    /// The file could not be written.
    #[error(transparent)]
    Write(#[from] PrivateFileError),
}

/// Why [`load_shell_identity`] could not produce a shell identity.
#[derive(Debug, thiserror::Error)]
pub enum LoadShellIdentityError {
    /// The file could not be read.
    #[error(transparent)]
    Io(#[from] FsError),
    /// The file's contents are not valid JSON.
    #[error("the shell identity at this path is not valid JSON: {0}")]
    Parse(String),
    /// The parsed wire shape is not a well-formed shell identity.
    #[error(transparent)]
    Malformed(#[from] MalformedTmuxShellIdentityError),
}

/// Reads and validates the shell identity at `path`.
///
/// # Errors
///
/// Returns [`LoadShellIdentityError::Io`] when the file could not be read,
/// [`LoadShellIdentityError::Parse`] when it is not valid JSON, and
/// [`LoadShellIdentityError::Malformed`] when it fails
/// [`ShellIdentity::try_from`].
pub(crate) async fn load_shell_identity(
    files: &dyn FileSystem,
    path: &Path,
) -> Result<ShellIdentity, LoadShellIdentityError> {
    let bytes = files.read(path).await?;
    let wire: ShellIdentityWire =
        serde_json::from_slice(&bytes).map_err(|error| LoadShellIdentityError::Parse(error.to_string()))?;
    Ok(ShellIdentity::try_from(wire)?)
}

/// Why [`read_lifecycle`] could not produce a lifecycle history.
#[derive(Debug, thiserror::Error)]
pub enum ReadLifecycleError {
    /// The file could not be read.
    #[error(transparent)]
    Io(#[from] FsError),
    /// The bytes read are not a well-formed lifecycle history.
    #[error(transparent)]
    Malformed(#[from] MalformedTmuxLifecycleError),
}

/// Reads and decodes the lifecycle history at `path`.
///
/// # Errors
///
/// Returns [`ReadLifecycleError::Io`] when the file could not be read, and
/// [`ReadLifecycleError::Malformed`] when its bytes are not a well-formed
/// history.
pub(crate) async fn read_lifecycle(
    files: &dyn FileSystem,
    path: &Path,
) -> Result<Vec<LifecycleFrame>, ReadLifecycleError> {
    let bytes = files.read_prefix(path, super::MAX_LIFECYCLE_BYTES).await?;
    Ok(decode_lifecycle_frames(&bytes)?)
}

/// Writes `"1"` to `path`, mode `0600`: `createPrivateSignal`.
///
/// # Errors
///
/// Returns [`PrivateFileError`] when the file could not be written.
pub(crate) async fn create_private_signal(seams: &FileSeams<'_>, path: &Path) -> Result<(), PrivateFileError> {
    seams.private_files.write(path, b"1").await
}

/// Polls for `path` to exist, deleting it once it does.
///
/// # Errors
///
/// Returns [`FsError`] when a probe fails for a reason other than the file
/// not being there yet.
pub(crate) async fn wait_for_signal(seams: &FileSeams<'_>, path: &Path) -> Result<(), FsError> {
    loop {
        match seams.files.metadata(path).await {
            Ok(_) => {
                let _ = seams.files.remove(path).await;
                return Ok(());
            }
            Err(FsError::NotFound(_)) => {
                seams.timer.sleep(Duration::from_nanos(super::POLL_NS)).await;
            }
            Err(error) => return Err(error),
        }
    }
}

/// A wait for a signal file was asked to stop before it arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the wait for a tmux signal file was cancelled")]
pub(crate) struct TmuxPeerCancelledError;

/// Why [`wait_for_signal_before_deadline`] gave up waiting for a signal file.
#[derive(Debug, thiserror::Error)]
pub(crate) enum WaitForSignalError {
    /// `cancelled` was set before the signal file appeared.
    #[error(transparent)]
    Cancelled(#[from] TmuxPeerCancelledError),
    /// `deadline` passed before the signal file appeared.
    #[error(transparent)]
    TimedOut(#[from] TmuxPeerTimeoutError),
    /// A probe of the signal file failed for a reason other than it not
    /// existing yet.
    #[error(transparent)]
    Io(#[from] FsError),
}

/// Polls for `path` to exist before `deadline` passes, deleting it once it
/// does, and stopping early if `cancelled` is set.
///
/// # Errors
///
/// Returns [`WaitForSignalError::Cancelled`] when `cancelled` is set,
/// [`WaitForSignalError::TimedOut`] when `deadline` passes first, and
/// [`WaitForSignalError::Io`] when a probe fails outright.
pub(crate) async fn wait_for_signal_before_deadline(
    seams: &FileSeams<'_>,
    clock: &dyn Clock,
    path: &Path,
    deadline: PeerDeadline,
    cancelled: &CancelToken,
) -> Result<(), WaitForSignalError> {
    loop {
        if cancelled.is_cancelled() {
            return Err(TmuxPeerCancelledError.into());
        }
        let remaining_ms = deadline.remaining(clock)?;
        match seams.files.metadata(path).await {
            Ok(_) => {
                let _ = seams.files.remove(path).await;
                return Ok(());
            }
            Err(FsError::NotFound(_)) => {
                let remaining = Duration::from_millis(u64::try_from(remaining_ms).unwrap_or(0));
                seams
                    .timer
                    .sleep(Duration::from_nanos(super::POLL_NS).min(remaining))
                    .await;
            }
            Err(error) => return Err(error.into()),
        }
    }
}

/// One tmux backend's own artifact paths, in the order `cleanupFiles` and
/// `cleanupFilesChecked` delete them.
fn artifact_paths(paths: &Paths) -> [&str; 11] {
    [
        paths.config.as_str(),
        paths.lifecycle.as_str(),
        paths.shell_identity.as_str(),
        paths.manifest.as_str(),
        paths.manifest_ready.as_str(),
        paths.release.as_str(),
        paths.command_release.as_str(),
        paths.bootstrap.as_str(),
        paths.command.as_str(),
        paths.marker_socket.as_str(),
        paths.capture_socket.as_str(),
    ]
}

/// Deletes every artifact a backend owns, ignoring every failure.
pub(crate) async fn cleanup_files(files: &dyn FileSystem, paths: &Paths) {
    for path in artifact_paths(paths) {
        let _ = files.remove(Path::new(path)).await;
    }
}

/// Deletes every artifact a backend owns, stopping at the first failure that
/// is not the artifact already being gone.
///
/// # Errors
///
/// Returns [`FsError`] from the first deletion that failed for a reason other
/// than the artifact not existing.
pub(crate) async fn cleanup_files_checked(files: &dyn FileSystem, paths: &Paths) -> Result<(), FsError> {
    for path in artifact_paths(paths) {
        match files.remove(Path::new(path)).await {
            Ok(()) | Err(FsError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
