//! One tmux-backed terminal session: starting it, recovering it after a
//! restart, and every operation it supports while it runs.
//!
//! - `beginCapture`'s manual `setFilePermissions` after `listen()` has no
//!   Rust counterpart: [`trogonai_harness_host::private_listener::PrivateListeners::bind`]'s
//!   own contract already guarantees the bound socket is owner-only.
//! - `acceptCapture`'s `acceptBeforeDeadline`/`receiveBeforeDeadline` polling
//!   helpers collapse into single calls: both
//!   [`trogonai_harness_host::private_listener::PrivateListener::accept`] and
//!   [`trogonai_harness_host::private_listener::PrivateConnection::receive_exact`] already
//!   wait up to a `Duration` and report "not yet" rather than blocking past
//!   it, so nothing here re-implements the poll loop.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_host::background_process::{BackgroundProcessError, BackgroundProcesses};
use trogonai_harness_host::clock::Timer;
use trogonai_harness_host::fs::{FileSystem, FsError};
use trogonai_harness_host::private_file::{PrivateFileError, PrivateFiles};
use trogonai_harness_host::private_listener::{
    PrivateConnection, PrivateListener, PrivateListenerError, PrivateListeners,
};
use trogonai_harness_host::private_root::PrivateRoots;
use trogonai_harness_host::process::ProcessSpawn;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{Clock, Environment, trace_log};

use crate::render::Dimensions;

use super::{
    CleanupOwnedNamespaceWithEvidenceError, EnsureNamespaceError, FileSeams, InspectPaneError,
    InvalidTmuxBackendIdentityError, LauncherConfig, LifecycleFrame, LifecycleKind, LoadOwnedManifestError,
    LoadShellIdentityError, ManifestWire, NamespaceSeams, OwnedPaneState, OwnerEvidence, Paths, PeerDeadline,
    PrivateSocketExistsError, ReadLifecycleError, ScreenCapture, ShellIdentity, TmuxCommandError, TmuxPeerTimeoutError,
    TmuxProbeError, ValidateOwnedPaneError, WriteLauncherConfigError, WriteTmuxBufferError, cleanup_files,
    cleanup_owned_namespace_with_evidence, cleanup_socket_if_unused, create_private_signal, ensure_namespace,
    inspect_pane, kill_session_at, load_owned_manifest, load_shell_identity, owned_session_present,
    private_socket_exists, probe, quote_shell_word, read_lifecycle, run_tmux, run_tmux_no_output, validate_owned_pane,
    write_launcher_config, write_manifest, write_tmux_buffer,
};

use crate::tmux_session::constants::WAIT_FOR_PREPARED_DEADLINE_MS;

/// The host capabilities a [`Backend`] needs, bundled so no method grows an
/// unwieldy argument list.
///
/// `Backend` stores none of these: every method takes the bundle it needs by
/// reference, the same per-call shape [`NamespaceSeams`] and
/// `super::LauncherSeams` already use.
pub struct BackendSeams<'a> {
    /// Ordinary file access: the metadata probes `deinitRetainingOwnedNamespace`
    /// and `closeCaptureServer` make, and every artifact read or removed.
    pub files: &'a dyn FileSystem,
    /// Writes the manifest, the launcher configuration, and every signal
    /// file.
    pub private_files: &'a dyn PrivateFiles,
    /// Runs every `tmux` invocation.
    pub processes: &'a dyn ProcessSpawn,
    /// Captures the owned pane's process instance token, and confirms it is
    /// still the same process on recovery.
    pub background_processes: &'a dyn BackgroundProcesses,
    /// Opens the tmux socket's parent directory to stat it.
    pub roots: &'a dyn PrivateRoots,
    /// Binds the capture socket, and accepts a screen-capture connection on
    /// it.
    pub listeners: &'a dyn PrivateListeners,
    /// Reads monotonic time for every deadline a `Backend` method waits on.
    pub clock: &'a dyn Clock,
    /// Waits between polls, without blocking a real thread.
    pub timer: &'a dyn Timer,
    /// Reads the deadline-shortening test override.
    pub environment: &'a dyn Environment,
    /// Records why a cleanup or a recovery gave up.
    pub tracer: &'a Arc<Tracer>,
}

impl<'a> BackendSeams<'a> {
    /// The narrower bundle [`super::files`]'s pure functions take.
    fn file_seams(&self) -> FileSeams<'a> {
        FileSeams {
            files: self.files,
            private_files: self.private_files,
            processes: self.background_processes,
            timer: self.timer,
        }
    }

    /// The narrower bundle the checked cleanup family takes.
    fn namespace_seams(&self) -> NamespaceSeams<'a> {
        NamespaceSeams {
            files: self.files,
            processes: self.processes,
            background_processes: self.background_processes,
            roots: self.roots,
            listeners: self.listeners,
            clock: self.clock,
            timer: self.timer,
            environment: self.environment,
            tracer: self.tracer,
        }
    }
}

/// The tmux control socket was not created where the runtime expected it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the tmux control socket was not created where trogonai expected")]
pub(crate) struct TmuxSocketMissingError;

/// Why [`Backend::wait_for_prepared`] gave up waiting for the launcher.
#[derive(Debug, thiserror::Error)]
pub(crate) enum WaitForPreparedError {
    /// The lifecycle history could not be read.
    #[error(transparent)]
    Read(#[from] ReadLifecycleError),
    /// The launcher did not report itself prepared before the deadline.
    #[error(transparent)]
    NotPrepared(#[from] TmuxLauncherNotPreparedError),
}

/// The launcher did not report itself prepared before its deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the tmux launcher did not report itself prepared in time")]
pub(crate) struct TmuxLauncherNotPreparedError;

/// Why [`Backend::start`] could not bring up a tmux-backed session.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StartTmuxBackendError {
    /// `tmux` could not be confirmed usable.
    #[error(transparent)]
    Probe(#[from] TmuxProbeError),
    /// `backend_identity` is not a well-formed backend identity.
    #[error(transparent)]
    InvalidIdentity(#[from] InvalidTmuxBackendIdentityError),
    /// The launcher configuration could not be written.
    #[error(transparent)]
    Config(#[from] WriteLauncherConfigError),
    /// The control socket could not be inspected.
    #[error(transparent)]
    SocketProbe(#[from] PrivateSocketExistsError),
    /// The global tmux namespace option is already someone else's.
    #[error(transparent)]
    Namespace(#[from] EnsureNamespaceError),
    /// A `tmux` invocation did not run, or ran without success.
    #[error(transparent)]
    Command(#[from] TmuxCommandError),
    /// The control socket was not created where the runtime expected it.
    #[error(transparent)]
    SocketMissing(#[from] TmuxSocketMissingError),
    /// The freshly created pane could not be inspected.
    #[error(transparent)]
    Pane(#[from] InspectPaneError),
    /// The pane's owning process instance token could not be captured.
    #[error(transparent)]
    Capture(#[from] BackgroundProcessError),
    /// The manifest, or one of the signal files that follow it, could not be
    /// written.
    #[error(transparent)]
    Manifest(#[from] PrivateFileError),
    /// The launcher did not report itself prepared in time.
    #[error(transparent)]
    Prepared(#[from] WaitForPreparedError),
}

/// No owned tmux session was found to recover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("no owned tmux session was found to recover")]
pub struct TmuxRecoveryMissingError;

/// Why [`Backend::recover`] could not reattach to a previously started
/// session.
#[derive(Debug, thiserror::Error)]
pub enum RecoverTmuxBackendError {
    /// `tmux` could not be confirmed usable.
    #[error(transparent)]
    Probe(#[from] TmuxProbeError),
    /// `backend_identity` is not a well-formed backend identity.
    #[error(transparent)]
    InvalidIdentity(#[from] InvalidTmuxBackendIdentityError),
    /// The manifest recorded for this backend could not be loaded.
    #[error(transparent)]
    Manifest(#[from] LoadOwnedManifestError),
    /// No owned session remains to recover.
    #[error(transparent)]
    Missing(#[from] TmuxRecoveryMissingError),
    /// Whether an owned session is present could not be established.
    #[error(transparent)]
    Ownership(#[from] OwnedSessionPresentErrorAlias),
    /// The owned pane could not be validated.
    #[error(transparent)]
    Pane(#[from] ValidateOwnedPaneError),
}

// `OwnedSessionPresentError` is imported under an alias so its variant name
// does not collide, in prose, with `RecoverTmuxBackendError::Ownership`.
use super::OwnedSessionPresentError as OwnedSessionPresentErrorAlias;

/// The screen-capture connection did not authenticate as this backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the screen capture connection did not authenticate as this backend")]
pub struct TmuxCaptureIdentityMismatchError;

/// No screen capture has been started for this backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("no screen capture has been started for this backend")]
pub struct NoCaptureServerError;

/// Why [`Backend::begin_capture`] could not start relaying a pane's output.
#[derive(Debug, thiserror::Error)]
pub enum BeginCaptureError {
    /// The capture socket could not be bound.
    #[error(transparent)]
    Bind(#[from] PrivateListenerError),
    /// The `tmux pipe-pane` invocation did not run, or ran without success.
    #[error(transparent)]
    Command(#[from] TmuxCommandError),
}

/// Why [`Backend::accept_capture`] could not hand back a screen-capture
/// connection.
#[derive(Debug, thiserror::Error)]
pub enum AcceptCaptureError {
    /// [`Backend::begin_capture`] was never called, or its capture server
    /// has since been closed.
    #[error(transparent)]
    NotStarted(#[from] NoCaptureServerError),
    /// Nothing connected, or the connection did not send its identity,
    /// before the deadline.
    #[error(transparent)]
    TimedOut(#[from] TmuxPeerTimeoutError),
    /// The connection's identity did not match this backend's.
    #[error(transparent)]
    Mismatch(#[from] TmuxCaptureIdentityMismatchError),
    /// The capture socket itself failed.
    #[error(transparent)]
    Listener(#[from] PrivateListenerError),
}

/// The launcher has not written the launched shell's identity yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the launcher has not reported the shell's identity yet")]
pub struct TmuxRecoveryShellIdentityMissingError;

/// Why [`Backend::shell_identity`] could not report the launched shell's
/// identity.
#[derive(Debug, thiserror::Error)]
pub enum ShellIdentityError {
    /// The launcher has not written the shell's identity yet.
    #[error(transparent)]
    Missing(#[from] TmuxRecoveryShellIdentityMissingError),
    /// The identity file exists but could not be read or parsed.
    #[error(transparent)]
    Load(#[from] LoadShellIdentityError),
}

/// Why [`Backend::capture_screen`] could not capture the pane.
#[derive(Debug, thiserror::Error)]
pub enum CaptureScreenError {
    /// The pane could not be inspected.
    #[error(transparent)]
    Pane(#[from] InspectPaneError),
    /// The `tmux capture-pane` invocation did not run, or ran without
    /// success.
    #[error(transparent)]
    Command(#[from] TmuxCommandError),
}

/// One tmux-backed terminal session: a session, its launched shell, and
/// everything the runtime recorded about owning both.
///
/// Holds no seams; every method takes the [`BackendSeams`] it needs.
pub(crate) struct Backend {
    backend_identity: String,
    executable: String,
    paths: Paths,
    manifest: ManifestWire,
    capture_server: Option<Box<dyn PrivateListener>>,
    pane_dead: bool,
}

impl Backend {
    /// Starts a new tmux session running the launcher, and waits for it to
    /// report itself prepared.
    ///
    /// On any failure once the launcher configuration has been written, every artifact `start`
    /// created is cleaned up before the error is returned; on any failure once `new-session`
    /// has succeeded, the session itself is also killed first.
    pub(crate) async fn start(
        seams: &BackendSeams<'_>,
        durable_root: &str,
        transport_root: &str,
        backend_identity: &str,
        executable: &str,
        dimensions: Dimensions,
        config: &LauncherConfig,
    ) -> Result<Self, StartTmuxBackendError> {
        probe(seams.processes).await?;
        let paths = Paths::init(durable_root, transport_root, backend_identity)?;
        cleanup_files(seams.files, &paths).await;
        write_launcher_config(&seams.file_seams(), Path::new(&paths.config), config).await?;

        match Self::start_session(seams, &paths, backend_identity, executable, dimensions).await {
            Ok(backend) => Ok(backend),
            Err(error) => {
                cleanup_files(seams.files, &paths).await;
                Err(error)
            }
        }
    }

    async fn start_session(
        seams: &BackendSeams<'_>,
        paths: &Paths,
        backend_identity: &str,
        executable: &str,
        dimensions: Dimensions,
    ) -> Result<Self, StartTmuxBackendError> {
        let quoted_executable = quote_shell_word(executable);
        let quoted_config = quote_shell_word(&paths.config);
        let launcher_command = format!("exec {quoted_executable} {} {quoted_config}", super::LAUNCHER_MODE);

        private_socket_exists(seams.roots, &paths.socket).await?;
        ensure_namespace(seams.processes, paths).await?;

        let columns = dimensions.columns().to_string();
        let rows = dimensions.rows().to_string();
        run_tmux_no_output(
            seams.processes,
            &paths.socket,
            &[
                "new-session",
                "-d",
                "-s",
                &paths.session_name,
                "-n",
                "terminal",
                "-x",
                &columns,
                "-y",
                &rows,
                &launcher_command,
            ],
        )
        .await?;

        match Self::finish_start(seams, paths, backend_identity, executable).await {
            Ok(backend) => Ok(backend),
            Err(error) => {
                kill_session_at(seams.processes, &paths.socket, &paths.session_name).await;
                cleanup_socket_if_unused(seams.processes, seams.roots, &paths.socket).await;
                Err(error)
            }
        }
    }

    async fn finish_start(
        seams: &BackendSeams<'_>,
        paths: &Paths,
        backend_identity: &str,
        executable: &str,
    ) -> Result<Self, StartTmuxBackendError> {
        // Tmux creates this socket outside the private-state APIs. Verify its mode
        // instead of chmodding a path this host did not open itself.
        if !private_socket_exists(seams.roots, &paths.socket).await? {
            return Err(TmuxSocketMissingError.into());
        }
        run_tmux_no_output(
            seams.processes,
            &paths.socket,
            &["set-option", "-g", super::NAMESPACE_OPTION, super::NAMESPACE_VALUE],
        )
        .await?;
        run_tmux_no_output(
            seams.processes,
            &paths.socket,
            &["set-option", "-w", "-t", &paths.session_name, "remain-on-exit", "on"],
        )
        .await?;
        run_tmux_no_output(
            seams.processes,
            &paths.socket,
            &[
                "set-option",
                "-t",
                &paths.session_name,
                super::NAMESPACE_OPTION,
                backend_identity,
            ],
        )
        .await?;

        let pane = inspect_pane(seams.processes, paths).await?;
        let token = seams.background_processes.capture_token(&pane.pane_pid)?;
        let manifest = ManifestWire {
            schema_version: 1,
            backend_identity: backend_identity.to_owned(),
            session_name: paths.session_name.clone(),
            pane_id: pane.pane_id.clone(),
            pane_pid: pane.pane_pid.clone(),
            pane_process_token: token.to_string(),
        };
        write_manifest(&seams.file_seams(), Path::new(&paths.manifest), &manifest).await?;
        create_private_signal(&seams.file_seams(), Path::new(&paths.manifest_ready)).await?;

        let backend = Self {
            backend_identity: backend_identity.to_owned(),
            executable: executable.to_owned(),
            paths: paths.clone(),
            manifest,
            capture_server: None,
            pane_dead: pane.dead,
        };
        Self::wait_for_prepared(seams, &backend.paths).await?;
        Ok(backend)
    }

    /// Reattaches to a session a previous `start` created and this process
    /// (or an earlier one) still owns.
    pub(crate) async fn recover(
        seams: &BackendSeams<'_>,
        durable_root: &str,
        transport_root: &str,
        backend_identity: &str,
        executable: &str,
    ) -> Result<Self, RecoverTmuxBackendError> {
        probe(seams.processes).await?;
        let paths = Paths::init(durable_root, transport_root, backend_identity)?;
        let manifest = load_owned_manifest(seams.files, &paths, backend_identity).await?;

        if !owned_session_present(seams.processes, seams.roots, &paths, backend_identity).await? {
            return Err(TmuxRecoveryMissingError.into());
        }

        let pane_state = match validate_owned_pane(
            seams.processes,
            seams.background_processes,
            &paths,
            OwnerEvidence::Manifest(manifest.clone()),
        )
        .await
        {
            Ok(state) => state,
            Err(error) => {
                trace_log!(
                    seams.tracer,
                    "terminal_host",
                    "tmux recovery ownership retained backend={backend_identity} \
                     stage=pane-validation err={error}"
                );
                return Err(error.into());
            }
        };

        let pane_dead = match pane_state {
            OwnedPaneState::Missing => return Err(TmuxRecoveryMissingError.into()),
            OwnedPaneState::Present(dead) => dead,
        };

        Ok(Self {
            backend_identity: backend_identity.to_owned(),
            executable: executable.to_owned(),
            paths,
            manifest,
            capture_server: None,
            pane_dead,
        })
    }

    /// Releases every in-memory resource this backend holds, without
    /// touching the tmux session or any artifact on disk.
    ///
    /// Consumes `self`: nothing further can be done with a backend once this returns.
    pub(crate) async fn deinit(mut self, seams: &BackendSeams<'_>) {
        self.close_capture_server(seams).await;
    }

    /// Like [`Self::deinit`], but first records whether the capture socket
    /// was still present, for a caller that is retaining the runtime's ownership
    /// evidence rather than giving it up.
    pub(crate) async fn deinit_retaining_owned_namespace(mut self, seams: &BackendSeams<'_>) {
        self.stop_capture(seams).await;
        let capture_socket_present = !matches!(
            seams.files.metadata(Path::new(&self.paths.capture_socket)).await,
            Err(FsError::NotFound(_))
        );
        let backend_identity = self.backend_identity.clone();
        trace_log!(
            seams.tracer,
            "terminal_host",
            "tmux recovery ownership retained backend={backend_identity} \
             capture_socket_present={capture_socket_present}"
        );
        self.deinit(seams).await;
    }

    /// Starts relaying the pane's output to a fresh capture socket.
    pub(crate) async fn begin_capture(&mut self, seams: &BackendSeams<'_>) -> Result<(), BeginCaptureError> {
        self.close_capture_server(seams).await;
        let capture_socket = Path::new(&self.paths.capture_socket);
        let _ = seams.files.remove(capture_socket).await;
        self.capture_server = Some(seams.listeners.bind(capture_socket).await?);

        let quoted_executable = quote_shell_word(&self.executable);
        let quoted_socket = quote_shell_word(&self.paths.capture_socket);
        let quoted_identity = quote_shell_word(&self.backend_identity);
        let command = format!(
            "exec {quoted_executable} {} {quoted_socket} {quoted_identity}",
            super::CAPTURE_MODE
        );

        match run_tmux_no_output(
            seams.processes,
            &self.paths.socket,
            &["pipe-pane", "-O", "-t", &self.paths.target, &command],
        )
        .await
        {
            Ok(()) => Ok(()),
            Err(error) => {
                self.close_capture_server(seams).await;
                Err(error.into())
            }
        }
    }

    /// Waits for, and takes, the one connection a screen-capture request
    /// makes to [`Self::begin_capture`]'s socket, confirming it authenticates
    /// as this backend.
    pub(crate) async fn accept_capture(
        &mut self,
        seams: &BackendSeams<'_>,
    ) -> Result<Box<dyn PrivateConnection>, AcceptCaptureError> {
        match self.accept_capture_inner(seams).await {
            Ok(connection) => Ok(connection),
            Err(error) => {
                self.stop_capture(seams).await;
                Err(error)
            }
        }
    }

    async fn accept_capture_inner(
        &mut self,
        seams: &BackendSeams<'_>,
    ) -> Result<Box<dyn PrivateConnection>, AcceptCaptureError> {
        let server = self.capture_server.as_ref().ok_or(NoCaptureServerError)?;
        let deadline = PeerDeadline::init(super::CAPTURE_ACCEPT_DEADLINE_MS, seams.clock, seams.environment);

        let within = remaining_duration(deadline, seams.clock)?;
        let mut connection = server.accept(within).await?.ok_or(TmuxPeerTimeoutError)?;

        let within = remaining_duration(deadline, seams.clock)?;
        let identity = connection.receive_exact(32, within).await?;
        if identity != self.backend_identity.as_bytes() {
            return Err(TmuxCaptureIdentityMismatchError.into());
        }
        Ok(connection)
    }

    /// Stops relaying the pane's output, and closes the capture socket.
    pub(crate) async fn stop_capture(&mut self, seams: &BackendSeams<'_>) {
        let _ = run_tmux_no_output(
            seams.processes,
            &self.paths.socket,
            &["pipe-pane", "-t", &self.paths.target],
        )
        .await;
        self.close_capture_server(seams).await;
    }

    /// Releases the launcher to start the shell.
    pub(crate) async fn release(&self, seams: &BackendSeams<'_>) -> Result<(), PrivateFileError> {
        create_private_signal(&seams.file_seams(), Path::new(&self.paths.release)).await
    }

    /// Releases the launcher to run its queued command.
    pub(crate) async fn release_command(&self, seams: &BackendSeams<'_>) -> Result<(), PrivateFileError> {
        create_private_signal(&seams.file_seams(), Path::new(&self.paths.command_release)).await
    }

    /// Reads the launcher's lifecycle history.
    pub(crate) async fn lifecycle(&self, seams: &BackendSeams<'_>) -> Result<Vec<LifecycleFrame>, ReadLifecycleError> {
        read_lifecycle(seams.files, Path::new(&self.paths.lifecycle)).await
    }

    /// Reads the launched shell's identity.
    pub(crate) async fn shell_identity(&self, seams: &BackendSeams<'_>) -> Result<ShellIdentity, ShellIdentityError> {
        match load_shell_identity(seams.files, Path::new(&self.paths.shell_identity)).await {
            Ok(identity) => Ok(identity),
            Err(LoadShellIdentityError::Io(FsError::NotFound(_))) => Err(TmuxRecoveryShellIdentityMissingError.into()),
            Err(error) => Err(error.into()),
        }
    }

    /// Captures the pane's screen contents and status.
    pub(crate) async fn capture_screen(&self, seams: &BackendSeams<'_>) -> Result<ScreenCapture, CaptureScreenError> {
        let pane = inspect_pane(seams.processes, &self.paths).await?;
        let bytes = run_tmux(
            seams.processes,
            &self.paths.socket,
            &["capture-pane", "-p", "-e", "-t", &self.paths.target],
        )
        .await?;
        Ok(ScreenCapture {
            bytes,
            dimensions: pane.dimensions,
            cursor_row: pane.cursor_row,
            cursor_column: pane.cursor_column,
            cursor_visible: pane.cursor_visible,
            cursor_shape: pane.cursor_shape,
            cursor_blinking: pane.cursor_blinking,
            alternate_screen: pane.alternate_screen,
            origin: pane.origin,
            autowrap: pane.autowrap,
            insert: pane.insert,
            mouse_tracking: pane.mouse_tracking,
            application_cursor_keys: pane.application_cursor_keys,
            application_keypad: pane.application_keypad,
            // tmux 3.2+ does not expose bracketed paste, focus tracking,
            // keyboard protocol, or synchronized-update state.
            exact_modes_available: false,
        })
    }

    /// Whether the program in the pane asked for application cursor keys.
    pub(crate) async fn application_cursor_keys(&self, seams: &BackendSeams<'_>) -> Result<bool, InspectPaneError> {
        Ok(inspect_pane(seams.processes, &self.paths)
            .await?
            .application_cursor_keys)
    }

    /// Loads `bytes` into a tmux buffer and pastes it into the pane.
    pub(crate) async fn write(
        &self,
        seams: &BackendSeams<'_>,
        bytes: &[u8],
        paste: bool,
    ) -> Result<(), WriteTmuxBufferError> {
        let buffer_name = format!("trogonai-{}", self.backend_identity);
        write_tmux_buffer(
            seams.processes,
            &self.paths.socket,
            &self.paths.target,
            &buffer_name,
            bytes,
            paste,
        )
        .await
    }

    /// Resizes the tmux window to `dimensions`.
    pub(crate) async fn resize(
        &self,
        seams: &BackendSeams<'_>,
        dimensions: Dimensions,
    ) -> Result<(), TmuxCommandError> {
        let columns = dimensions.columns().to_string();
        let rows = dimensions.rows().to_string();
        run_tmux_no_output(
            seams.processes,
            &self.paths.socket,
            &[
                "resize-window",
                "-t",
                &self.paths.session_name,
                "-x",
                &columns,
                "-y",
                &rows,
            ],
        )
        .await
    }

    /// Kills the tmux session and cleans up every artifact this backend
    /// owns, best-effort.
    pub(crate) async fn kill_session(&mut self, seams: &BackendSeams<'_>) {
        self.stop_capture(seams).await;
        kill_session_at(seams.processes, &self.paths.socket, &self.paths.session_name).await;
        cleanup_files(seams.files, &self.paths).await;
        cleanup_socket_if_unused(seams.processes, seams.roots, &self.paths.socket).await;
    }

    /// Kills the tmux session and cleans up every artifact this backend
    /// owns, stopping at the first failure and reporting it.
    pub(crate) async fn cleanup_checked(
        &self,
        seams: &BackendSeams<'_>,
    ) -> Result<(), CleanupOwnedNamespaceWithEvidenceError> {
        cleanup_owned_namespace_with_evidence(
            &seams.namespace_seams(),
            &self.paths,
            &self.backend_identity,
            OwnerEvidence::Manifest(self.manifest.clone()),
        )
        .await
    }

    /// Whether the pane has already exited, as of the last time this
    /// backend's ownership was established.
    pub(crate) fn pane_is_dead(&self) -> bool {
        self.pane_dead
    }

    /// Builds a `Backend` directly from its fields, without running [`Self::start`].
    ///
    /// Test-only: lets a caller outside this module (`native_session::session`'s
    /// tests, which hold a `Backend` behind `Session.tmux_backend`) exercise a
    /// method that only needs an already-started backend, without paying for a
    /// real tmux launch.
    #[cfg(test)]
    pub(crate) fn for_tests(
        backend_identity: String,
        executable: String,
        paths: Paths,
        manifest: ManifestWire,
        pane_dead: bool,
    ) -> Self {
        Self {
            backend_identity,
            executable,
            paths,
            manifest,
            capture_server: None,
            pane_dead,
        }
    }

    /// Waits for the launcher to append a `prepared` frame to the lifecycle
    /// history, polling until [`WAIT_FOR_PREPARED_DEADLINE_MS`] passes.
    async fn wait_for_prepared(seams: &BackendSeams<'_>, paths: &Paths) -> Result<(), WaitForPreparedError> {
        let deadline = PeerDeadline::init(WAIT_FOR_PREPARED_DEADLINE_MS, seams.clock, seams.environment);
        loop {
            let remaining_ms = match deadline.remaining(seams.clock) {
                Ok(remaining_ms) => remaining_ms,
                Err(_) => return Err(TmuxLauncherNotPreparedError.into()),
            };
            match read_lifecycle(seams.files, Path::new(&paths.lifecycle)).await {
                Ok(frames) => {
                    if matches!(frames.first(), Some(frame) if frame.kind == LifecycleKind::Prepared) {
                        return Ok(());
                    }
                }
                Err(ReadLifecycleError::Io(FsError::NotFound(_))) => {}
                Err(error) => return Err(error.into()),
            }
            let remaining = Duration::from_millis(u64::try_from(remaining_ms).unwrap_or(0));
            seams
                .timer
                .sleep(Duration::from_nanos(super::POLL_NS).min(remaining))
                .await;
        }
    }

    /// Closes the capture server, if one is open, and best-effort removes
    /// its socket.
    async fn close_capture_server(&mut self, seams: &BackendSeams<'_>) {
        self.capture_server = None;
        let capture_socket = self.paths.capture_socket.clone();
        match seams.files.remove(Path::new(&capture_socket)).await {
            Ok(()) | Err(FsError::NotFound(_)) => {}
            Err(error) => {
                trace_log!(
                    seams.tracer,
                    "terminal_host",
                    "tmux capture socket cleanup failed path={capture_socket} err={error}"
                );
            }
        }
    }
}

/// The time remaining before `deadline` passes, as a [`Duration`], floored
/// at the caller's own retry granularity by [`PeerDeadline::remaining`]
/// itself returning an error once it would be zero or negative.
fn remaining_duration(deadline: PeerDeadline, clock: &dyn Clock) -> Result<Duration, TmuxPeerTimeoutError> {
    let remaining_ms = deadline.remaining(clock)?;
    Ok(Duration::from_millis(u64::try_from(remaining_ms).unwrap_or(0)))
}

/// Recovers the session named `backend_identity`, if there is one, and kills
/// it, discarding any error either step produces.
pub(crate) async fn cleanup_owned_namespace(
    seams: &BackendSeams<'_>,
    durable_root: &str,
    transport_root: &str,
    backend_identity: &str,
) {
    let Ok(mut backend) = Backend::recover(seams, durable_root, transport_root, backend_identity, "").await else {
        return;
    };
    backend.kill_session(seams).await;
    backend.deinit(seams).await;
}

#[cfg(test)]
mod tests;
