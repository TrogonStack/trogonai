//! What the Docker sandbox crates and the container test fixtures share: how an engine says a container is gone, and
//! the names that tie a container to a test process.

mod missing_container;

pub use missing_container::is_missing_container;

/// Label naming the test process lifeline a container goes with. The fixtures in `trogon_nats::test_support` set it and
/// remove the containers of a lifeline that ended; an engine sets it through
/// `trogon_sandbox_providers::BollardEngine::with_test_lifeline`.
pub const TEST_LIFELINE_LABEL: &str = "org.trogonai.test-lifeline";

/// Variable a test sets to hand its lifeline container's id to a Docker worker it starts. Never set in production.
pub const TEST_LIFELINE_CONTAINER_ENV: &str = "SANDBOX_DOCKER_TEST_LIFELINE_CONTAINER";
