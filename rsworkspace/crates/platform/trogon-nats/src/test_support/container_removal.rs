use testcontainers_modules::testcontainers::bollard::{
    Docker, errors::Error as DockerError, query_parameters::RemoveContainerOptionsBuilder,
};

use super::lifeline::{gone, settled};

/// Removes a test container and its anonymous volumes at once. Podman's forced removal waits out the 10 s stop timeout
/// of a process that ignores SIGTERM, such as Node as PID 1, so this kills first. A container that already stopped
/// refuses the kill; the removal reports any real failure.
pub async fn kill_then_remove(docker: &Docker, id: &str) -> Result<(), DockerError> {
    let _ = docker.kill_container(id, None).await;
    let options = RemoveContainerOptionsBuilder::default().force(true).v(true).build();
    docker.remove_container(id, Some(options)).await
}

/// Whether the engine still has the container, running or not. A test that waits for a removal asks this instead of
/// connecting to the published port: another process may listen on a freed port, and a Linux connection to an unused
/// port can even connect to itself.
pub async fn container_exists(docker: &Docker, id: &str) -> Result<bool, DockerError> {
    match settled(|| docker.inspect_container(id, None)).await {
        Ok(_) => Ok(true),
        Err(error) if gone(&error, id) => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests;
