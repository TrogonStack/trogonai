//! Answers a worker's request for the environment a new command should get.
//!
//! The responder subscribes to `sandbox.egress.runtime_env.{lease_id}` and replies with the sentinels of the runtime
//! bindings added so far. It holds no real value: [`RuntimeBindings::environment`] returns sentinels and the reply type
//! only encodes sentinels. A command started before a binding does not see it, because its environment is fixed at
//! start.

use std::sync::Arc;

use futures_util::StreamExt;
use tokio::task::JoinHandle;
use trogon_sandbox_contract::{EnvVarName, LeaseId};
use trogon_sandbox_protocol::RuntimeEnvironment;
use trogon_sandbox_protocol::subjects::egress_runtime_environment;

use crate::runtime_binding::RuntimeBindings;

/// The reply body for the bindings held now.
pub fn current_environment(bindings: &RuntimeBindings) -> RuntimeEnvironment {
    let pairs = bindings.environment();
    let named: Vec<(EnvVarName, _)> = pairs
        .iter()
        .filter_map(|(variable, sentinel)| EnvVarName::new(variable.clone()).ok().map(|name| (name, sentinel)))
        .collect();
    RuntimeEnvironment::new(named)
}

/// Serves [`RuntimeEnvironment`] replies for one lease.
pub struct RuntimeEnvironmentResponder {
    bindings: Arc<RuntimeBindings>,
    lease: LeaseId,
}

impl RuntimeEnvironmentResponder {
    pub fn new(bindings: Arc<RuntimeBindings>, lease: LeaseId) -> Self {
        Self { bindings, lease }
    }

    /// Subscribes and replies on its own task. The subscription is registered with the server before this returns.
    /// Abort the handle to stop.
    pub async fn start(self, client: async_nats::Client) -> Result<JoinHandle<()>, async_nats::Error> {
        let mut subscription = client.subscribe(egress_runtime_environment(&self.lease)).await?;
        client.flush().await?;
        Ok(tokio::spawn(async move {
            while let Some(message) = subscription.next().await {
                let Some(reply_to) = message.reply else {
                    continue;
                };
                let body = current_environment(&self.bindings).encode();
                if let Err(error) = client.publish(reply_to, body.into()).await {
                    tracing::warn!(%error, "runtime environment reply was not published");
                }
            }
        }))
    }
}

#[cfg(test)]
#[cfg_attr(dylint_lib = "trogon_dylint_lints", allow(inline_module_block))]
mod tests {
    use super::*;
    use crate::secret_substitution::SecretSubstitution;
    use trogon_sandbox_contract::{DomainPattern, InjectHosts};
    use trogon_sandbox_protocol::{RealValue, SentinelRegistry};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn current_environment_holds_the_sentinel_and_not_the_value() -> TestResult {
        let substitution = SecretSubstitution::new(Arc::new(SentinelRegistry::new()));
        let bindings = RuntimeBindings::new(
            substitution,
            InjectHosts::new(vec![DomainPattern::new("api.example.com")?])?,
        );
        let real = "sk-live-runtime-real-value-0123456789";
        let binding = bindings.bind("k1", "OPENAI_API_KEY", "secret/one", RealValue::new(real.to_owned()))?;
        let payload = current_environment(&bindings).encode();
        let text = String::from_utf8(payload)?;
        assert!(text.contains(binding.sentinel().as_str()));
        assert!(text.contains("OPENAI_API_KEY"));
        assert!(!text.contains(real));
        Ok(())
    }

    #[test]
    fn bind_refuses_a_variable_that_is_not_an_environment_name() -> TestResult {
        let substitution = SecretSubstitution::new(Arc::new(SentinelRegistry::new()));
        let bindings = RuntimeBindings::new(
            substitution,
            InjectHosts::new(vec![DomainPattern::new("api.example.com")?])?,
        );
        let result = bindings.bind("k1", "BAD NAME", "secret/one", RealValue::new("value".to_owned()));
        assert!(result.is_err());
        Ok(())
    }
}
