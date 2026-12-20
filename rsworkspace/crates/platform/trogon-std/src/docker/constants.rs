/// Label naming the test process lifeline a container goes with. The fixtures in `trogon_nats::test_support` set it and
/// remove the containers of a lifeline that ended; an engine sets it through
/// `trogon_sandbox_providers::BollardEngine::with_test_lifeline`.
pub const TEST_LIFELINE_LABEL: &str = "org.trogonai.test-lifeline";

/// Variable a test sets to hand its lifeline container's id to a Docker worker it starts. Never set in production.
pub const TEST_LIFELINE_CONTAINER_ENV: &str = "SANDBOX_DOCKER_TEST_LIFELINE_CONTAINER";

/// Variable a test sets to `true`, along with [`TEST_LIFELINE_CONTAINER_ENV`], to give the worker's containers PID
/// namespaces of their own, as in production, and tie them to the lifeline by label only. Podman does not remove a
/// killed container that shares another's PID namespace while an exec, such as an open terminal, still runs in it.
pub const TEST_LIFELINE_LABEL_ONLY_ENV: &str = "SANDBOX_DOCKER_TEST_LIFELINE_LABEL_ONLY";
