//! Starting one cluster node. Routes reach a node by its container name, so unlike an unnamed server a failed
//! attempt has to be removed before the name can be used again.

use testcontainers_modules::nats::Nats;
use testcontainers_modules::testcontainers::{
    ContainerRequest, TestcontainersError,
    bollard::{errors::Error as BollardError, query_parameters::RemoveContainerOptionsBuilder},
    core::client::docker_client_instance,
};

use super::super::{START_ATTEMPTS, TestServer};
use crate::telemetry::fixture_diagnostics::is_transient_docker_failure;

#[cfg(test)]
mod tests;

/// What the Docker and Podman daemons say when the host port they picked for a container is already taken.
const PORT_COLLISIONS: [&str; 2] = ["address already in use", "port is already allocated"];

/// Starts the node `build` describes, trying again on another port, a bounded number of times, when the one
/// Docker picked is taken. `unshared_network` is the node's network when no other node is on it.
pub(super) async fn start_node(
    name: &str,
    unshared_network: Option<&str>,
    build: impl Fn() -> ContainerRequest<Nats>,
) -> TestServer {
    TestServer::start_recovering(START_ATTEMPTS, true, build, is_port_collision, || {
        discard_failed_node(name, unshared_network)
    })
    .await
}

fn is_port_collision(error: &TestcontainersError) -> bool {
    is_transient_docker_failure(error) && {
        let message = error.to_string();
        PORT_COLLISIONS.iter().any(|collision| message.contains(collision))
    }
}

/// testcontainers returns no handle for a node that failed to start, so its container stays `Created`. It also
/// tries to remove the network while that container is still on it, which Podman refuses; a network left that
/// way counts as someone else's on the next attempt and is never removed.
async fn discard_failed_node(name: &str, unshared_network: Option<&str>) {
    let docker = match docker_client_instance().await {
        Ok(docker) => docker,
        Err(error) => {
            eprintln!("cannot remove failed NATS node {name}: {error}");
            return;
        }
    };
    let options = RemoveContainerOptionsBuilder::new().force(true).v(true).build();
    report_leftover(name, docker.remove_container(name, Some(options)).await);
    if let Some(network) = unshared_network {
        report_leftover(network, docker.remove_network(network).await);
    }
}

/// A failed removal is reported rather than raised, so the start failure stays the one the test shows. Nothing
/// to remove is expected: the create may have failed, or the network may already be gone.
fn report_leftover(name: &str, removal: Result<(), BollardError>) {
    match removal {
        Ok(()) | Err(BollardError::DockerResponseServerError { status_code: 404, .. }) => {}
        Err(error) => eprintln!("failed NATS node left {name} behind: {error}"),
    }
}
