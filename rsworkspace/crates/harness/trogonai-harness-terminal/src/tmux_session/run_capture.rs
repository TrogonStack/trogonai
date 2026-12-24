//! Running the screen-capture relay process end to end: `runCapture` and

use std::path::Path;
use std::time::Duration;

use trogonai_harness_host::private_listener::{PrivateListenerError, PrivateListeners};
use trogonai_harness_host::standard_input::{StandardInput, StandardInputError};

use super::{is_capture_mode, valid_backend_identity};

use crate::tmux_session::constants::CAPTURE_BUFFER_BYTES;

/// Everything [`run_capture`] reaches the host through.
pub struct CaptureSeams<'a> {
    /// Dials the capture socket [`super::backend::Backend::begin_capture`]
    /// bound.
    pub listeners: &'a dyn PrivateListeners,
    /// This process's own standard input, which `tmux pipe-pane` feeds a
    /// pane's output into.
    pub stdin: &'a mut dyn StandardInput,
}

/// Why [`run_capture`] could not relay a pane's output.
#[derive(Debug, thiserror::Error)]
pub enum RunCaptureError {
    /// The host does not support this terminal backend.
    #[error("this host cannot back a tmux terminal")]
    Unsupported,
    /// The launcher arguments, path, or identity are invalid.
    #[error("that is not a valid capture invocation")]
    InvalidInvocation,
    /// Dialing the capture socket, or writing to it, failed.
    #[error("the capture socket could not be reached: {0}")]
    Peer(#[from] PrivateListenerError),
    /// Reading this process's own standard input failed.
    #[error("standard input could not be read: {0}")]
    Stdin(#[from] StandardInputError),
}

/// `runCapture`: dials the capture socket a tmux backend bound, identifies
/// itself, and relays this process's standard input to it until standard
/// input ends.
///
/// # Errors
///
/// Returns [`RunCaptureError::Unsupported`] when this host cannot back a
/// tmux terminal at all. Returns [`RunCaptureError::InvalidInvocation`] when
/// `args` does not invoke the capture relay. Returns
/// [`RunCaptureError::Peer`] when the socket could not be dialed or a write
/// to it failed, and [`RunCaptureError::Stdin`] when a read from standard
/// input failed.
pub async fn run_capture(seams: &mut CaptureSeams<'_>, args: &[String]) -> Result<(), RunCaptureError> {
    if !crate::host::is_supported() {
        return Err(RunCaptureError::Unsupported);
    }
    if !is_capture_mode(args) {
        return Err(RunCaptureError::InvalidInvocation);
    }
    let socket_path = Path::new(args[2].as_str());
    let backend_identity = args[3].as_str();
    if !socket_path.is_absolute() || !valid_backend_identity(backend_identity) {
        return Err(RunCaptureError::InvalidInvocation);
    }

    let mut connection = seams.listeners.connect(socket_path, Duration::ZERO).await?;
    connection.respond(backend_identity.as_bytes()).await?;

    let mut buffer = [0u8; CAPTURE_BUFFER_BYTES];
    loop {
        let count = seams.stdin.read(&mut buffer).await?;
        if count == 0 {
            return Ok(());
        }
        connection.respond(&buffer[..count]).await?;
    }
}

#[cfg(test)]
mod tests;
