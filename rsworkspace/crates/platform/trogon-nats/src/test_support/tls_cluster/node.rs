//! Starting one cluster node. Routes reach a node by its container name, so another attempt can only reuse it
//! once the failed one is removed, which every start does.

use testcontainers_modules::nats::Nats;
use testcontainers_modules::testcontainers::ContainerRequest;

use super::super::{TestServer, start_retries::StartRetries};

#[cfg(test)]
mod tests;

/// Starts the node `build` describes, trying again on another port, a bounded number of times, when the one
/// Docker picked is taken.
pub(super) async fn start_node(build: impl Fn() -> ContainerRequest<Nats>) -> TestServer {
    TestServer::start_attempting(StartRetries::port_collisions_only(), true, build).await
}
