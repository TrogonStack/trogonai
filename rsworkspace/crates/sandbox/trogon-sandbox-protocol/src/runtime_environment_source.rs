//! Where a worker gets the runtime binding sentinels for a command it is about to start.
//!
//! Every worker path that starts a command in a lease with an egress proxy asks a [`RuntimeEnvironmentSource`] and
//! layers the answer under the command's own environment, so a binding made after the lease started is usable by
//! the next command. [`NatsRuntimeEnvironment`] asks the lease's proxy over NATS. A failure is logged and answers
//! with nothing: a command that starts without the variable simply cannot use the binding, and no secret is involved.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use tracing::warn;
use trogon_sandbox_contract::LeaseId;

use crate::fetch_runtime_environment;

/// How long a command start waits for the proxy's answer.
pub const RUNTIME_ENVIRONMENT_TIMEOUT: Duration = Duration::from_secs(2);

/// Where the variables a new command should get for a lease's runtime bindings come from.
#[async_trait]
pub trait RuntimeEnvironmentSource: Send + Sync {
    /// Variable and sentinel pairs. Empty when the lease has none or the source could not be reached.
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

/// Layers `runtime` under a command's own environment: a variable the command sets itself is kept.
pub fn layer_under_command_env(command: &mut BTreeMap<String, String>, runtime: Vec<(String, String)>) {
    for (variable, sentinel) in runtime {
        command.entry(variable).or_insert(sentinel);
    }
}

/// Layers `runtime` over a lease's start environment, replacing a variable it already sets.
pub fn layer_over_lease_env(lease: &mut Vec<(String, String)>, runtime: Vec<(String, String)>) {
    for (variable, sentinel) in runtime {
        lease.retain(|(key, _)| *key != variable);
        lease.push((variable, sentinel));
    }
}

#[cfg(test)]
mod tests;
