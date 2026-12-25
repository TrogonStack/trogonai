use testcontainers_modules::testcontainers::bollard::{
    Docker, errors::Error as DockerError, query_parameters::RemoveContainerOptionsBuilder,
};

/// Removes a test container and its anonymous volumes at once. Podman's forced removal waits out the 10 s stop timeout
/// of a process that ignores SIGTERM, such as Node as PID 1, so this kills first. A container that already stopped
/// refuses the kill; the removal reports any real failure.
pub async fn kill_then_remove(docker: &Docker, id: &str) -> Result<(), DockerError> {
    let _ = docker.kill_container(id, None).await;
    let options = RemoveContainerOptionsBuilder::default().force(true).v(true).build();
    docker.remove_container(id, Some(options)).await
}

#[cfg(test)]
mod tests;
