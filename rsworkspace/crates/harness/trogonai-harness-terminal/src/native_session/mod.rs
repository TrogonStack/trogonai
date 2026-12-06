//! The portable domain half of the native pty terminal backend.

//! `actions` and `replay` cover the durable-only half of `readAction`, `launchFailureCode`,
//! `engine_checkpoint_unavailable_reason`, `replayEngine`, `replay_feed_error_is_corrupt`,
//! `reconstructEngine`, `replayFromStart`, `screenUnavailable` and `screenDurable`.

#![expect(
    dead_code,
    reason = "Explicit host seams preserve ownership boundaries at the call site."
)]

mod actions;
mod config;
mod constants;
mod control;
mod facts;
mod launch;
mod mutations;
mod recovery;
mod registry;
mod replay;
mod run_control_marker;
mod run_launcher;
mod session;
mod session_driver;
mod supported_registry;
mod tmux_frames;
mod work_tracker;
mod write_payload;

pub use config::{is_control_mode, is_launcher_mode};
pub use run_control_marker::{RunControlMarkerError, run_control_marker};
pub use work_tracker::WorkTracker;

pub use registry::{RegistrySeams, UnsupportedRegistry};
pub use session_driver::SessionDriver;
pub use supported_registry::{InitRegistryError, SupportedHostRegistry, SupportedHostRegistryError};

/// `LauncherConfig`, `validate_launcher_config`, `InvalidNativeLauncherConfigError`
/// and `write_private_launcher_file` are named from `trogonai-harness-cli`, once
/// `runLauncher`'s tail is composed there: see
/// [`run_launcher::LauncherControlSeams`]'s doc comment for why that
/// composition cannot live in this crate. No `#[expect(unused_imports)]`
/// here, for the same reason `ControlKind`'s own re-export below has none.
pub use config::{
    InvalidNativeLauncherConfig, InvalidNativeLauncherConfigError, LauncherConfig, validate_launcher_config,
    write_private_launcher_file,
};
#[expect(unused_imports, reason = "retained for launcher control-file encoding and decoding")]
pub(crate) use control::{
    CONTROL_FRAME_LEN, ControlFrame, InvalidControlFrameError, MarkerKind, accept_marker_transition,
    decode_control_frame, encode_control_frame,
};
/// `ControlKind`, `write_control_fd`, `StartupFailure`, `ControlPhase` and
/// `control_finished` are named from `trogonai-harness-cli`, once `runLauncher`'s tail is
/// composed there: see [`run_launcher::LauncherControlSeams`]'s doc comment
/// for why that composition cannot live in this crate. No `#[expect(unused_imports)]`
/// here because a plain `pub` re-export is part of this crate's public API
/// surface and is never flagged as unused regardless of what, if anything,
/// inside this crate calls it.
pub use control::{ControlKind, ControlPhase, StartupFailure, control_finished, write_control_fd};
#[expect(unused_imports, reason = "retained for incomplete graceful-close handling")]
pub(crate) use recovery::force_close_signal_incomplete;
#[expect(unused_imports, reason = "retained for graceful-close signal completion")]
pub(crate) use recovery::terminal_signal_completed;
#[expect(
    unused_imports,
    reason = "session recovery uses direct module paths; these re-exports support process-signal integration"
)]
pub(crate) use recovery::{SignalTarget, matches_signal_target};

pub(crate) use facts::projected_facts;

#[expect(unused_imports, reason = "retained for terminal input write integration")]
pub(crate) use write_payload::{encode_write_payload, key_sequence};

#[expect(unused_imports, reason = "retained for native terminal launch and wait integration")]
pub(crate) use launch::{outcome_from_term, pinned_shell, return_outcome_is_terminal};

#[expect(unused_imports, reason = "retained for tmux startup-frame accounting")]
pub(crate) use tmux_frames::{tmux_shell_pid, tmux_startup_frame_count, tmux_terminal_frame};

/// Named from `trogonai-harness-cli`'s composition of `runLauncher`'s tail, the impure
/// entry point this backend re-execs into: it binds the control socket,
/// calls `trogonai-harness-host-native`'s `run_launcher_tail`, and hands this control loop
/// the spawned child. See [`run_launcher::LauncherControlSeams`]'s doc
/// comment for why that composition lives outside this crate.
pub use run_launcher::{
    LauncherControlConfig, LauncherControlFailed, LauncherControlOutcome, LauncherControlSeams, run_launcher_control,
};

pub use crate::native_session::constants::MAX_LAUNCHER_CONFIG_BYTES;
pub(crate) use crate::native_session::constants::{
    COMMAND_RELEASE_BYTE, CONTROL_MODE, CONTROL_NONCE_LEN, CONTROL_POLL_MS, DEFAULT_DIMENSIONS, GRACEFUL_CLOSE_MS,
    LAUNCHER_MODE, MARKER_ACK_TIMEOUT_MS, MARKER_FRAME_LEN, MARKER_FRAME_TIMEOUT_MS, WAIT_POLL_NS,
};
#[cfg(test)]
pub(crate) use crate::native_session::constants::{MAX_READ_BYTES, MAX_SESSIONS};

#[cfg(test)]
mod tests;
