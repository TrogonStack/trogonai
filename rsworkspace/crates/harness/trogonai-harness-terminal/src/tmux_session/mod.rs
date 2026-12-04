//! Types and pure operations shared by tmux terminal sessions.

#![cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the impure half of the tmux backend calls these crate-visible \
                  items and is blocked on the trogonai-host terminal seam another agent \
                  is building; this module-scoped expectation stays fulfilled as \
                  long as any one item under it is still uncalled, so it must come \
                  out in the same change that lands that half, not be trimmed \
                  item by item"
    )
)]

mod backend;
mod config;
mod constants;
mod deadline;
mod diagnostics;
mod files;
mod launcher;
mod lifecycle;
mod manifest;
mod ownership;
mod pane;
mod paths;
mod run_capture;
mod run_launcher;
mod tmux;

pub use config::{
    InvalidTmuxLauncherConfig, InvalidTmuxLauncherConfigError, LauncherConfig, is_capture_mode, is_launcher_mode,
};
pub use files::{TmuxLifecycleTooLarge, TmuxLifecycleTooLargeError, WriteLifecycleError};
pub use lifecycle::{LifecycleFrame, LifecycleKind};
pub use manifest::{AuthenticatedProcessIdentity, ShellIdentity};
pub use pane::ScreenCapture;
pub use paths::{InvalidTmuxBackendIdentity, InvalidTmuxBackendIdentityError, Paths};
pub use run_capture::{CaptureSeams, RunCaptureError, run_capture};
pub use run_launcher::{LauncherSeams, RunLauncherError, run_launcher};

// Each remaining group is a re-export whose only caller left is a specific, still-unported
// reference function, named in its own `expect` reason below; each fires because there is no
// caller for it outside this module until that function lands.
pub use backend::BackendSeams;
pub(crate) use backend::{
    AcceptCaptureError, Backend, BeginCaptureError, CaptureScreenError, RecoverTmuxBackendError, ShellIdentityError,
    StartTmuxBackendError, cleanup_owned_namespace,
};
#[expect(
    unused_imports,
    reason = "consumed by `LaunchFailureCode`'s `From` impls in native_session/actions.rs, \
              landing alongside this re-export"
)]
pub(crate) use backend::{TmuxLauncherNotPreparedError, WaitForPreparedError};
#[cfg(test)]
pub(crate) use backend::{TmuxRecoveryMissingError, TmuxRecoveryShellIdentityMissingError};
pub(crate) use config::quote_shell_word;
pub(crate) use config::validate_launcher_config;
pub(crate) use deadline::{ControlPhase, PeerDeadline, TmuxPeerTimeoutError};
pub(crate) use diagnostics::log_cleanup_failure;
pub(crate) use files::{
    FileSeams, LoadShellIdentityError, ReadLifecycleError, WaitForSignalError, WriteLauncherConfigError,
    WriteShellIdentityError, cleanup_files, create_private_signal, load_shell_identity, read_lifecycle,
    wait_for_signal, wait_for_signal_before_deadline, write_launcher_config, write_lifecycle, write_manifest,
    write_shell_identity,
};
pub(crate) use files::{LoadManifestError, LoadOwnedManifestError, cleanup_files_checked, load_owned_manifest};
pub(crate) use launcher::{FrameOutcome, WriteTmuxBufferError, handle_marker_frame, write_tmux_buffer};
#[cfg(test)]
pub(crate) use lifecycle::LIFECYCLE_FRAME_BYTES;
pub(crate) use lifecycle::{
    MalformedTmuxLifecycleError, MarkerKind, decode_lifecycle_frames, encode_lifecycle_frame, lifecycle_append_fits,
};
pub(crate) use manifest::{
    MalformedTmuxManifestError, MalformedTmuxShellIdentityError, ManifestWire, OwnerEvidence, ShellIdentityWire,
};
#[expect(
    unused_imports,
    reason = "Explicit host seams preserve ownership boundaries at the call site."
)]
pub(crate) use ownership::{AbsenceSeams, CleanupOwnedNamespaceCheckedError, cleanup_owned_namespace_checked};
pub(crate) use ownership::{
    CleanupOwnedNamespaceWithEvidenceError, NamespaceSeams, OwnedSessionPresentError, PrivateSocketExistsError,
    cleanup_owned_namespace_with_evidence, cleanup_socket_if_unused, owned_session_present, private_socket_exists,
};
pub(crate) use pane::{MalformedTmuxPaneError, PANE_STATUS_FORMAT, Pane, parse_pane, parse_version};
pub(crate) use paths::valid_backend_identity;
pub(crate) use tmux::{
    EnsureNamespaceError, InspectPaneError, OwnedPaneState, ensure_namespace, inspect_pane, kill_session_at,
};
pub(crate) use tmux::{
    RequireSavedPaneProcessAbsentError, SessionExistsError, TmuxCleanupIncompleteError, TmuxCommandError,
    TmuxCommandFailedError, TmuxIncompatibleError, TmuxProbeError, TmuxRecoveryIdentityUnavailableError,
    TmuxRecoveryReplacedError, TmuxUnavailableError, ValidateNamespaceError, ValidateOwnedPaneError, probe,
    require_saved_pane_process_absent, run_tmux, run_tmux_no_output, session_exists, validate_namespace,
    validate_owned_pane,
};

pub(crate) use crate::tmux_session::constants::{
    CAPTURE_ACCEPT_DEADLINE_MS, CLEANUP_SETTLE_DEADLINE_MS, COMMAND_RELEASE_DEADLINE_MS, CONTROL_NONCE_LEN,
    DEADLINE_POLL_MS, MARKER_COMMAND_ARRIVAL_DEADLINE_MS, MARKER_CONNECTED_FRAME_DEADLINE_MS, MARKER_FRAME_LEN,
    MARKER_SHELL_START_DEADLINE_MS, MAX_LAUNCHER_CONFIG_BYTES, MAX_LIFECYCLE_BYTES, MINIMUM_TMUX_MAJOR,
    MINIMUM_TMUX_MINOR, NAMESPACE_OPTION, NAMESPACE_VALUE, POLL_NS,
};
pub use crate::tmux_session::constants::{CAPTURE_MODE, LAUNCHER_MODE, MARKER_ACKNOWLEDGEMENT_TIMEOUT_MS};
#[cfg(test)]
pub(crate) use crate::tmux_session::constants::{MARKER_ACKNOWLEDGEMENT_DELIVERY_MARGIN_MS, MAX_COMMAND_OUTPUT_BYTES};

#[cfg(test)]
mod tests;
