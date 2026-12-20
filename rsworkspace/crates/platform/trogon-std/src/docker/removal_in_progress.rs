//! Whether an engine error means a container is already being removed.

use bollard::errors::Error::{self, DockerResponseServerError};

/// Whether `error`, answering a request to remove a container, says the engine is already removing it.
///
/// Docker removes an auto-remove container by itself once it is killed, and answers 409 to a removal that arrives
/// meanwhile. The container is still there and must not count as gone. Docker uses 409 for other refusals too, such
/// as removing a running container without force, so the message decides.
pub fn is_removal_in_progress(error: &Error) -> bool {
    matches!(error, DockerResponseServerError { status_code: 409, message }
        if message.starts_with("removal of container ") && message.ends_with(" is already in progress"))
}

#[cfg(test)]
mod tests;
