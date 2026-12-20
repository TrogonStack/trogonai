//! Sentinels for secrets bound to a running lease.
//!
//! A runtime binding (Agent Vault `Bind`) is added to the lease's egress proxy after the lease started, so its sentinel
//! is not in the environment the lease was launched with. A command started afterwards gets it here: the terminal path
//! asks the lease's proxy for its [`RuntimeEnvironment`] and layers it over the lease environment and under the
//! command's own. Only sentinels can arrive, because [`RuntimeEnvironment`] refuses any value that is not
//! sentinel-shaped. A process that is already running keeps the environment it started with and never sees a binding
//! made later.

use std::time::Duration;

use async_trait::async_trait;
use tracing::warn;
use trogon_sandbox_contract::LeaseId;
use trogon_sandbox_protocol::fetch_runtime_environment;

/// How long a command start waits for the proxy's answer.
pub const RUNTIME_ENVIRONMENT_TIMEOUT: Duration = Duration::from_secs(2);

/// Where the variables a new command should get for a lease's runtime bindings come from.
#[async_trait]
pub trait RuntimeEnvironmentSource: Send + Sync {
    /// Variable and sentinel pairs. Empty when the lease has none or the source could not be reached: a command that
    /// starts without the variable simply cannot use the binding, and no secret is involved.
    async fn current(&self, lease: &LeaseId) -> Vec<(String, String)>;
}

/// Asks the lease's egress proxy over NATS.
pub struct NatsRuntimeEnvironment {
    client: async_nats::Client,
    timeout: Duration,
}

impl NatsRuntimeEnvironment {
    pub fn new(client: async_nats::Client) -> Self {
        Self {
            client,
            timeout: RUNTIME_ENVIRONMENT_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

#[async_trait]
impl RuntimeEnvironmentSource for NatsRuntimeEnvironment {
    async fn current(&self, lease: &LeaseId) -> Vec<(String, String)> {
        match fetch_runtime_environment(&self.client, lease, self.timeout).await {
            Ok(environment) => environment.into_env(),
            Err(error) => {
                warn!(%error, lease = %lease.as_str(), "runtime bindings are not in the new command's environment");
                Vec::new()
            }
        }
    }
}
