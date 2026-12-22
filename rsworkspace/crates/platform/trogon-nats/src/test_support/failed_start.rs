//! Removes what a container that failed to start leaves in Docker.
//!
//! testcontainers returns no handle for such a container, so it stays `Created`: neither a drop, the signal
//! watchdog, nor the process lifeline reaches a container that never ran. It also tries to remove the network
//! while that container is still on it, which Podman refuses. Each start therefore labels its container, which
//! is how the failed one is found again, named or not.

use testcontainers_modules::testcontainers::{
    ContainerRequest, Image, ImageExt,
    bollard::{Docker, errors::Error as BollardError, query_parameters::RemoveContainerOptionsBuilder},
    core::client::docker_client_instance,
};
use uuid::Uuid;

use super::first_start_gate;
use super::network::{containers_where, remove_if_unused};

#[cfg(test)]
pub(super) mod tests;

/// Names one start attempt.
const LABEL: &str = "org.trogonai.test-start-attempt";

/// Starts `request` with `start`. If that fails, removes the container, and the network if this start was the
/// one to create it, before handing back the error. A network that was already there is someone else's.
pub(super) async fn start_or_remove<I, T, E, Started>(
    request: ContainerRequest<I>,
    start: impl FnOnce(ContainerRequest<I>) -> Started,
) -> Result<T, E>
where
    I: Image,
    Started: Future<Output = Result<T, E>>,
{
    let attempt = Uuid::now_v7().simple().to_string();
    let request = request.with_label(LABEL, &attempt);
    let new_network = match request.network() {
        Some(network) if is_missing(network).await => Some(network.clone()),
        _ => None,
    };
    let started = first_start_gate(start(request)).await;
    if started.is_err() {
        remove(&attempt, new_network.as_deref()).await;
    }
    started
}

async fn is_missing(network: &str) -> bool {
    let Ok(docker) = docker_client_instance().await else {
        return false;
    };
    matches!(
        docker.inspect_network(network, None).await,
        Err(BollardError::DockerResponseServerError { status_code: 404, .. })
    )
}

/// A failed removal is reported rather than raised, so the start failure stays the one the test shows.
async fn remove(attempt: &str, network: Option<&str>) {
    let docker = match docker_client_instance().await {
        Ok(docker) => docker,
        Err(error) => {
            eprintln!("cannot remove what a failed testcontainer start left: {error}");
            return;
        }
    };
    if let Err(error) = remove_containers(&docker, attempt).await {
        eprintln!("failed testcontainer start left its container behind: {error}");
    }
    if let Some(network) = network
        && let Err(error) = remove_if_unused(&docker, network).await
    {
        eprintln!("failed testcontainer start left network {network} behind: {error}");
    }
}

async fn remove_containers(docker: &Docker, attempt: &str) -> Result<(), BollardError> {
    for id in containers_where(docker, "label", &format!("{LABEL}={attempt}")).await? {
        let options = RemoveContainerOptionsBuilder::new().force(true).v(true).build();
        match docker.remove_container(&id, Some(options)).await {
            // Docker is removing it already, or has: it does that itself for a tied container that stopped.
            Err(BollardError::DockerResponseServerError {
                status_code: 404 | 409, ..
            }) => {}
            removed => removed?,
        }
    }
    Ok(())
}
