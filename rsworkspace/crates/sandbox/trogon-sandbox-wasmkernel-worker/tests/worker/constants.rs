use std::time::Duration;

use trogon_sandbox_contract::ProviderKind;

pub(crate) const KIND: ProviderKind = ProviderKind::Wasmkernel;
/// Set for the test binary when it stands in for a host.
pub(crate) const FAKE_HOST_ARGS: &str = "WASMKERNEL_WORKER_TEST_HOST_ARGS";
/// The folder of the operator's kernel set, under the name wasmkernel's own tests use.
pub(crate) const KERNELS_ENV_VAR: &str = "WASMKERNEL_TEST_SET";
/// The most any answer or change of state may take on a busy machine.
pub(crate) const WAIT: Duration = Duration::from_secs(60);
pub(crate) const TENANT: &str = "acme";
pub(crate) const MAX_LEASES: u32 = 2;
/// Holds only what a test needs to see refused at once.
pub(crate) const FAKE_MAX_RUNNING: u32 = 5;
/// How long silence has to last to count as one.
pub(crate) const SILENCE: Duration = Duration::from_millis(500);
/// File names a careless script would trip over.
pub(crate) const NAMES: [&str; 9] = [
    "plain",
    "a b",
    "it's",
    "\"q\"",
    "$(id)`id`",
    "new\nline",
    "-rf",
    "end\n",
    "é*?[x]",
];
