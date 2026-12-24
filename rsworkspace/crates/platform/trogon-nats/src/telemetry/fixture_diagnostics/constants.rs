use std::time::Duration;

pub(super) const LABEL: &str = "io.nats-fixture.diagnostics";
// What testcontainers gives a request that sets no startup timeout.
pub(super) const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(60);
// Only bounds a Docker daemon that stops answering. Sizing a container reads its filesystem, which takes
// more than a second on a busy host, and those are the hosts whose fixtures fail.
pub(super) const COLLECTION_BUDGET: Duration = Duration::from_secs(10);
pub(super) const FIRST_SNAPSHOT: Duration = Duration::from_secs(1);
// How long to wait before looking again for a container the engine has not created yet.
pub(super) const CREATION_POLL: Duration = Duration::from_secs(5);
pub(super) const MAX_INPUT: usize = 64 * 1024;
pub(super) const MAX_LINE: usize = 2048;
pub(super) const MAX_RECORDS: usize = 64;
