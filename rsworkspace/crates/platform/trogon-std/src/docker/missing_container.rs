//! Whether an engine error means a container is gone.

use bollard::errors::Error::{self, DockerResponseServerError};

/// Whether `error`, answering a request for `container`, says the engine holds no such container.
///
/// Docker answers 404, and so does Podman unless the container is removed while the request is already running:
/// then Podman answers 500 and names the container. Its database names it by ID; a second lookup inside the request
/// names it as the request did, such as the wait for a stop that Podman's `kill` runs after SIGKILL when the killed
/// container removes itself first. A 500 that names another container, such as a removed dependency of this one,
/// says nothing about this one.
pub fn is_missing_container(error: &Error, container: &str) -> bool {
    match error {
        DockerResponseServerError { status_code: 404, .. } => true,
        DockerResponseServerError {
            status_code: 500,
            message,
        } => {
            message.contains(&format!(
                "no container with ID {container} found in database: no such container"
            )) || message.contains(&format!(
                "no container with name or ID \"{container}\" found: no such container"
            ))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests;
