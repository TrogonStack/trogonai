//! Whether an engine error means a container is in a state bollard does not know.

use bollard::errors::Error;

/// Whether a reply was rejected only because the engine described a container with a value bollard does not know.
///
/// Podman reports `stopping` while it stops a container and `stopped` before it has cleaned up, and bollard then
/// rejects the whole reply. Such a container is still there and must not count as stopped: Podman already says
/// `"Running":false` while its process is alive.
pub fn in_unknown_state(error: &Error) -> bool {
    matches!(error, Error::JsonDataError { message, .. } if message.starts_with("unknown variant"))
}

#[cfg(test)]
mod tests;
