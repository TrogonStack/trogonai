use std::time::Duration;
use tracing::warn;
use trogon_nats::NatsConfig;
use trogon_std::env::ReadEnv;

use crate::acp_prefix::AcpPrefix;
use crate::constants::{
    DEFAULT_CONNECT_TIMEOUT_SECS, DEFAULT_MAX_CONCURRENT_CLIENT_TASKS, DEFAULT_OPERATION_TIMEOUT,
    DEFAULT_PROMPT_TIMEOUT, ENV_CONNECT_TIMEOUT_SECS, ENV_OPERATION_TIMEOUT_SECS, ENV_PROMPT_TIMEOUT_SECS,
    MIN_TIMEOUT_SECS,
};

pub use crate::constants::{DEFAULT_ACP_PREFIX, ENV_ACP_PREFIX};

#[derive(Clone)]
pub struct Config {
    pub(crate) acp_prefix: AcpPrefix,
    pub(crate) nats: NatsConfig,
    pub(crate) operation_timeout: Duration,
    pub(crate) prompt_timeout: Duration,
    pub(crate) max_concurrent_client_tasks: usize,
}

impl Config {
    pub fn new(acp_prefix: AcpPrefix, nats: NatsConfig) -> Self {
        Self {
            acp_prefix,
            nats,
            operation_timeout: DEFAULT_OPERATION_TIMEOUT,
            prompt_timeout: DEFAULT_PROMPT_TIMEOUT,
            max_concurrent_client_tasks: DEFAULT_MAX_CONCURRENT_CLIENT_TASKS,
        }
    }

    pub fn with_operation_timeout(mut self, timeout: Duration) -> Self {
        self.operation_timeout = timeout;
        self
    }

    pub fn with_prompt_timeout(mut self, timeout: Duration) -> Self {
        self.prompt_timeout = timeout;
        self
    }

    pub fn with_max_concurrent_client_tasks(mut self, max: usize) -> Self {
        self.max_concurrent_client_tasks = max.max(1);
        self
    }

    pub fn acp_prefix(&self) -> &str {
        self.acp_prefix.as_str()
    }

    pub fn acp_prefix_ref(&self) -> &AcpPrefix {
        &self.acp_prefix
    }

    pub fn nats(&self) -> &NatsConfig {
        &self.nats
    }

    pub fn operation_timeout(&self) -> Duration {
        self.operation_timeout
    }

    /// Returns the configured timeout for prompt requests.
    pub fn prompt_timeout(&self) -> Duration {
        self.prompt_timeout
    }

    /// Returns the maximum concurrent client tasks (backpressure limit).
    ///
    /// A minimum of 1 avoids misconfiguration that would permanently reject all client messages.
    pub fn max_concurrent_client_tasks(&self) -> usize {
        self.max_concurrent_client_tasks
    }

    #[cfg(test)]
    pub(crate) fn for_test(acp_prefix: &str) -> Self {
        let nats = NatsConfig::new(vec!["localhost:4222".to_string()], trogon_nats::NatsAuth::None);
        Self::new(AcpPrefix::new(acp_prefix.to_string()).unwrap(), nats)
            .with_prompt_timeout(crate::constants::TEST_PROMPT_TIMEOUT)
    }
}

pub fn apply_timeout_overrides<E: ReadEnv>(mut config: Config, env_provider: &E) -> Config {
    if let Some(timeout) = timeout_from_env(env_provider, ENV_OPERATION_TIMEOUT_SECS) {
        config.operation_timeout = timeout;
    }
    if let Some(timeout) = timeout_from_env(env_provider, ENV_PROMPT_TIMEOUT_SECS) {
        config.prompt_timeout = timeout;
    }
    config
}

pub fn nats_connect_timeout<E: ReadEnv>(env_provider: &E) -> Duration {
    timeout_from_env(env_provider, ENV_CONNECT_TIMEOUT_SECS)
        .unwrap_or(Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS))
}

/// Whole seconds from `env_var`, when it is set to at least
/// [`MIN_TIMEOUT_SECS`]. Any other value is logged and ignored.
fn timeout_from_env<E: ReadEnv>(env_provider: &E, env_var: &'static str) -> Option<Duration> {
    let raw = env_provider.var(env_var).ok()?;
    match raw.parse::<u64>() {
        Ok(secs) if secs >= MIN_TIMEOUT_SECS => Some(Duration::from_secs(secs)),
        Ok(secs) => {
            warn!(
                env_var,
                value = secs,
                minimum = MIN_TIMEOUT_SECS,
                "environment variable is below the minimum timeout, using default"
            );
            None
        }
        Err(_) => {
            warn!(
                env_var,
                value = raw,
                "environment variable is not a valid integer, using default"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests;
