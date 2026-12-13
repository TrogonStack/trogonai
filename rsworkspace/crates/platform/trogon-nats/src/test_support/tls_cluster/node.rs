//! Starting one cluster node. Routes reach a node by its container name, so another attempt can only reuse it
//! once the failed one is removed, which every start does.

use testcontainers_modules::nats::Nats;
use testcontainers_modules::testcontainers::{
    ContainerRequest, TestcontainersError, bollard::errors::Error as BollardError, core::client::ClientError,
};

use super::super::{START_ATTEMPTS, TestServer};
use crate::telemetry::fixture_diagnostics::is_transient_docker_failure;

#[cfg(test)]
mod tests;

/// What the Docker and Podman daemons say when the host port they picked for a container is already taken.
const PORT_COLLISIONS: [&str; 2] = ["address already in use", "port is already allocated"];

/// Starts the node `build` describes, trying again on another port, a bounded number of times, when the one
/// Docker picked is taken.
pub(super) async fn start_node(build: impl Fn() -> ContainerRequest<Nats>) -> TestServer {
    TestServer::start_recovering(START_ATTEMPTS, true, build, is_port_collision).await
}

fn is_port_collision(error: &TestcontainersError) -> bool {
    is_transient_docker_failure(error)
        && matches!(
            error,
            TestcontainersError::Client(
                ClientError::CreateContainer(BollardError::DockerResponseServerError { message, .. })
                    | ClientError::StartContainer(BollardError::DockerResponseServerError { message, .. })
            ) if PORT_COLLISIONS.iter().any(|collision| message.contains(collision))
        )
}
