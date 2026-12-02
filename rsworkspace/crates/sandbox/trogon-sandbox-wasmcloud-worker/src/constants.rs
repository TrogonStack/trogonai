/// The export every guest must provide, and the one the runner imports.
pub const RUN_INTERFACE: &str = "wasi:cli/run@0.3.0";

/// What the composed component exports and the host routes requests to.
pub const HANDLER_INTERFACE: &str = "wasi:http/handler@0.3.0";

/// The stdio component's stdout export, which the guest imports.
pub const STDOUT_INTERFACE: &str = "wasi:cli/stdout@0.3.0";

/// The stdio component's stderr export, which the guest imports.
pub const STDERR_INTERFACE: &str = "wasi:cli/stderr@0.3.0";

/// The stdio component's capture export, which the runner imports.
pub const CAPTURE_INTERFACE: &str = "trogonstack:sandbox-wasmcloud/capture@0.1.0";

/// Request header carrying the per-attempt invocation token. Matches the runner crate.
pub const TOKEN_HEADER: &str = "x-trogon-run-token";

/// Environment variable the runner reads the token from. Matches the runner crate.
pub const TOKEN_ENV: &str = "TROGON_RUN_TOKEN";

/// The only path the runner serves.
pub const RUN_PATH: &str = "/run";

/// One WebAssembly linear memory page, in bytes.
pub const WASM_PAGE_BYTES: u64 = 65_536;

/// Most pages a 32-bit linear memory can ever have.
pub const MAX_WASM32_PAGES: u64 = 65_536;

/// File name of the built stdio component inside the runner directory.
pub const STDIO_ARTIFACT: &str = "trogon-sandbox-wasmcloud-stdio.wasm";

/// File name of the built runner component inside the runner directory.
pub const RUNNER_ARTIFACT: &str = "trogon-sandbox-wasmcloud-runner.wasm";

/// Where the build task puts the guest components, relative to the workspace root.
pub const DEFAULT_RUNNER_DIR: &str = "rsworkspace/target/components/sandbox-wasmcloud";

/// Most response body bytes the invoker reads. The runner caps each stream at 4 MiB, which is 5.6 MiB
/// of base64 apiece, so this leaves room for both plus the envelope.
pub const MAX_RUN_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// Most characters a DNS label holds.
pub const DNS_LABEL_MAX: usize = 63;

/// Annotation that lets Cosmonic Desktop run an image that is not signed.
pub const UNSIGNED_ANNOTATION: &str = "desktop.cosmonic.com/unsafe-allow-unsigned";

/// Media type of the config blob wasmCloud expects on a component image.
pub const WASM_CONFIG_MEDIA_TYPE: &str = "application/vnd.wasm.config.v0+json";

/// Media type of the component layer wasmCloud expects.
pub const WASM_LAYER_MEDIA_TYPE: &str = "application/wasm";

/// Annotation naming the lease a workload belongs to, so ownership can be told after a restart.
pub const LEASE_ANNOTATION: &str = "trogon.sandbox/lease";

/// Annotation naming the dispatch attempt a workload belongs to.
pub const ATTEMPT_ANNOTATION: &str = "trogon.sandbox/attempt";

/// How often workloads whose delete was not confirmed are retried.
pub const CLEANUP_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

/// Most layers a guest image may have.
pub const GUEST_PULL_MAX_LAYERS: usize = 4;

/// Most bytes one layer of a guest image may have.
pub const GUEST_PULL_MAX_LAYER_BYTES: u64 = 64 * 1024 * 1024;

/// Most bytes a guest image may have in all.
pub const GUEST_PULL_MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// How long pulling a guest image may take.
pub const GUEST_PULL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Default registry and repository prefix for published workloads.
pub const DEFAULT_PUBLISH_REGISTRY: &str = "oci.localhost:8200/trogon-sandbox";

/// Annotation naming the worker that placed a workload. Several workers may share a namespace, so
/// reconciliation only ever touches the workloads that carry its own id.
pub const WORKER_ANNOTATION: &str = "trogon.sandbox/worker";

/// The name every workload's single component has.
pub const COMPONENT_NAME: &str = "guest";

/// The label a washlet advertises its `--host-group` under.
pub const HOST_GROUP_LABEL: &str = "hostgroup";

/// Subjects of the heartbeats washlets publish, one per host.
pub const HOST_HEARTBEAT_SUBJECT: &str = "runtime.operator.heartbeat.>";

/// How recently a washlet must have sent a heartbeat to be placed on. Washlets beat every 15
/// seconds (measured on wash 2.7.0), so this tolerates one missed beat.
pub const DEFAULT_HOST_FRESHNESS_SECS: u64 = 30;

/// How long a washlet may take to answer a start, which includes pulling the image.
pub const NATS_START_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);

/// How long a washlet may take to answer a status or stop.
pub const NATS_REQUEST_DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);
