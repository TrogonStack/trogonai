//! `runControlMarker` is not part of this backend's own process: it is the
//! entire body of a short-lived process the launcher's bootstrap script
//! re-execs into from *inside* the shell it just started, once for the
//! shell becoming ready and again for a queued command starting. It dials
//! the control socket [`super::run_launcher::run_launcher_control`]'s
//! accepting side is already listening on, sends one frame identifying
//! which of those two events just happened, and reads back the one-byte
//! acknowledgement that tells it whether the frame was accepted.
//!
//! `writeAllFd` folds into [`trogonai_harness_host::private_listener::PrivateConnection::respond`]
//! for the one frame write, and `receiveSocketExact` folds into
//! [`trogonai_harness_host::private_listener::PrivateConnection::receive_exact`] for the
//! one-byte acknowledgement read.

use std::path::Path;
use std::time::Duration;

use trogonai_harness_host::private_listener::{PrivateListenerError, PrivateListeners};

use super::control::MarkerKind;
use super::{CONTROL_NONCE_LEN, MARKER_ACK_TIMEOUT_MS, MARKER_FRAME_LEN, is_control_mode};

/// Why [`run_control_marker`] could not authenticate a launched shell over
/// the control socket.
#[derive(Debug, thiserror::Error)]
pub enum RunControlMarkerError {
    /// The host does not support this terminal backend.
    #[error("this host cannot back a native pty terminal")]
    Unsupported,
    /// The launcher arguments, path, or identity are invalid.
    #[error("that is not a valid control marker invocation")]
    InvalidInvocation,
    /// Dialing the control socket, or writing to it, or reading its
    /// acknowledgement, failed.
    #[error("the control socket could not be reached: {0}")]
    Peer(#[from] PrivateListenerError),
    /// The peer read the marker frame but refused it.
    #[error("the control marker was rejected")]
    Rejected,
}

/// `runControlMarker`: dials the native pty control socket, sends the
/// nonce and event this shell was launched with, and returns once the peer
/// has acknowledged it.
///
/// # Errors
///
/// Returns [`RunControlMarkerError::Unsupported`] when this host cannot
/// back a native pty terminal at all. Returns
/// [`RunControlMarkerError::InvalidInvocation`] when `args` does not invoke
/// the control marker or its nonce or event argument is malformed. Returns
/// [`RunControlMarkerError::Peer`] when the socket could not be dialed, or
/// a write to it or a read from it failed. Returns
/// [`RunControlMarkerError::Rejected`] when the peer answered with anything
/// other than an acknowledgement byte of `1`.
pub async fn run_control_marker(
    listeners: &dyn PrivateListeners,
    args: &[String],
) -> Result<(), RunControlMarkerError> {
    if !crate::host::is_supported() {
        return Err(RunControlMarkerError::Unsupported);
    }
    if !is_control_mode(args) {
        return Err(RunControlMarkerError::InvalidInvocation);
    }
    let control_path = Path::new(args[2].as_str());
    let nonce = args[3].as_str();
    let event = args[4].as_str();
    if nonce.len() != CONTROL_NONCE_LEN {
        return Err(RunControlMarkerError::InvalidInvocation);
    }
    let kind = match event {
        "shell-ready" => MarkerKind::ShellReady,
        "command-started" => MarkerKind::CommandStarted,
        _ => return Err(RunControlMarkerError::InvalidInvocation),
    };

    let mut frame = [0u8; MARKER_FRAME_LEN];
    frame[..CONTROL_NONCE_LEN].copy_from_slice(nonce.as_bytes());
    frame[CONTROL_NONCE_LEN] = kind as u8;

    let mut connection = listeners.connect(control_path, Duration::ZERO).await?;
    connection.respond(&frame).await?;

    let ack_timeout = Duration::from_millis(u64::try_from(MARKER_ACK_TIMEOUT_MS).unwrap_or(15_000));
    let ack = connection.receive_exact(1, ack_timeout).await?;
    if ack.first() != Some(&1) {
        return Err(RunControlMarkerError::Rejected);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
