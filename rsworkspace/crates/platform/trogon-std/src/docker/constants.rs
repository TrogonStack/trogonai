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

/// The container states a listing covers, one request each, in this order.
///
/// `removing` is left out on purpose: Podman saves a container in that state before it removes the container's
/// storage and deletes it from its database, so a removal process killed in between leaves a container in
/// `removing` with no store entry (podman-container-tools/podman#30581). Every listing that includes such a
/// container then fails with 500
/// `getting container from store "<id>": container not known`, and a container being removed is gone for whoever
/// lists anyway. `restarting` is left out too: Podman rejects a status filter for a state it does not have (as it
/// rejects `dead`), and a container that restarts is running again by the next listing. `stopping` is queried
/// deliberately so its unknown-state decode error prevents cleanup from treating an incomplete inventory as empty.
pub const LISTED_STATES: [&str; 6] = ["created", "running", "paused", "exited", "dead", "stopping"];

/// The [`LISTED_STATES`] only one engine has, so the other refuses them as a status filter.
///
/// Podman has no `dead`, where Docker keeps containers no removal could finish. Docker has no `stopping`, in any
/// release up to 29.8, and answers 400 `invalid filter 'status=stopping'`.
pub const ENGINE_SPECIFIC_STATES: [&str; 2] = ["dead", "stopping"];

/// How long one state's listing may go on asking again while the engine describes a container in a state bollard
/// does not know, as Podman 4.9 does while a container stops (`stopping`, `stopped`).
pub const SETTLE_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// How long one state's listing request may take. A loaded host can take several seconds to answer a normal listing,
/// so this is separate from [`SETTLE_LIMIT`], which only bounds asking again while the engine describes a container
/// in a state bollard does not know.
pub const LIST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// How long to wait before asking again for a state whose reply bollard could not decode.
pub const RETRY_PAUSE: std::time::Duration = std::time::Duration::from_millis(50);
