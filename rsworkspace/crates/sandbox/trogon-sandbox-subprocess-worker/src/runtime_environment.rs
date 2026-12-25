//! Sentinels for secrets bound to a running lease.
//!
//! A runtime binding (Agent Vault `Bind`) is added to the lease's egress proxy after the lease started, so its sentinel
//! is not in the environment the lease was launched with. A command started afterwards gets it here: the terminal path
//! asks the lease's proxy for its [`trogon_sandbox_protocol::RuntimeEnvironment`] and layers it over the lease
//! environment and under the command's own. Only sentinels can arrive, because the environment refuses any value that
//! is not sentinel-shaped. A process that is already running keeps the environment it started with and never sees a
//! binding made later.
//!
//! The source and the fetch are shared with the other workers and live in `trogon-sandbox-protocol`.

pub use trogon_sandbox_protocol::{NatsRuntimeEnvironment, RUNTIME_ENVIRONMENT_TIMEOUT, RuntimeEnvironmentSource};
