//! Environment configuration and tenant-authority adapter for gateway
//! ingress. Source translators and executors are registered by the source
//! modules.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use board_domain::board::{Principal, PrincipalId};
use board_runtime::gateway_ingress::slack::{SlackExecutor, SlackSourceConfig, SlackTranslator};
use board_runtime::gateway_ingress::{
    DEFAULT_GATEWAY_POISON_RETENTION, GatewayFailure, GatewayIdentityResolver, GatewayIngress, GatewayIngressConfig,
    GatewayIngressHandle, GatewayStreamBinding,
};
use serde::Deserialize;
use trogon_std::env::ReadEnv;

use crate::Gateway;

use constants::{BINDINGS_ENV, SLACK_TEAMS_ENV};

mod constants;
mod github;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawGatewayStreamBinding {
    source: String,
    integration_id: String,
    stream_name: String,
    subject_prefix: String,
    consumer_name: Option<String>,
    connector_workload_id: String,
    ack_wait_seconds: Option<u64>,
    max_deliver: Option<i64>,
    nak_delay_seconds: Option<u64>,
    delivery_id_header: Option<String>,
    poison_retention_days: Option<u64>,
}

/// Reads and validates `BOARD_GATEWAY_INGRESS_BINDINGS`. An unset variable
/// disables gateway ingress.
pub fn config_from_env(env: &impl ReadEnv) -> Result<GatewayIngressConfig> {
    match env.var(BINDINGS_ENV) {
        Ok(value) => config_from_json(&value),
        Err(std::env::VarError::NotPresent) => Ok(GatewayIngressConfig::default()),
        Err(std::env::VarError::NotUnicode(_)) => bail!("{BINDINGS_ENV} is not valid unicode"),
    }
}

/// Parses and validates the gateway ingress binding document.
pub fn config_from_json(value: &str) -> Result<GatewayIngressConfig> {
    let raw: Vec<RawGatewayStreamBinding> =
        serde_json::from_str(value).context("invalid BOARD_GATEWAY_INGRESS_BINDINGS")?;
    let bindings = raw
        .into_iter()
        .map(|binding| {
            let integration =
                board_domain::gateway_ingress::GatewayIntegration::new(binding.source, binding.integration_id)?;
            let consumer_name = binding
                .consumer_name
                .unwrap_or_else(|| format!("board-{}-{}", integration.source(), integration.integration_id()));
            Ok(GatewayStreamBinding {
                integration,
                stream_name: binding.stream_name,
                subject_prefix: binding.subject_prefix,
                consumer_name,
                connector_workload_id: PrincipalId::try_from(binding.connector_workload_id)
                    .map_err(|_| anyhow::anyhow!("invalid connector workload id"))?,
                ack_wait: Duration::from_secs(binding.ack_wait_seconds.unwrap_or(30)),
                max_deliver: binding.max_deliver.unwrap_or(5),
                nak_delay: Duration::from_secs(binding.nak_delay_seconds.unwrap_or(2)),
                delivery_id_header: binding.delivery_id_header,
                poison_retention: binding
                    .poison_retention_days
                    .map_or(Ok(DEFAULT_GATEWAY_POISON_RETENTION), poison_retention)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let config = GatewayIngressConfig { bindings };
    config.validate()?;
    Ok(config)
}

fn poison_retention(days: u64) -> Result<Duration> {
    days.checked_mul(24 * 60 * 60)
        .map(Duration::from_secs)
        .context("poisonRetentionDays is too large")
}

/// Reads Slack source configuration. An unset variable is valid only when no
/// Slack gateway binding is enabled.
pub fn slack_config_from_env(env: &impl ReadEnv) -> Result<SlackSourceConfig> {
    match env.var(SLACK_TEAMS_ENV) {
        Ok(value) => {
            SlackSourceConfig::from_json(&value).map_err(|error| anyhow::anyhow!("invalid {SLACK_TEAMS_ENV}: {error}"))
        }
        Err(std::env::VarError::NotPresent) => Ok(SlackSourceConfig::default()),
        Err(std::env::VarError::NotUnicode(_)) => bail!("{SLACK_TEAMS_ENV} is not valid unicode"),
    }
}

/// Validates that every enabled Slack binding has a source configuration.
pub fn validate_slack_config(ingress: &GatewayIngressConfig, slack: &SlackSourceConfig) -> Result<()> {
    slack
        .validate_bindings(&ingress.bindings)
        .map_err(|error| anyhow::anyhow!(error))
}

/// Selects the bindings served by the Slack source runtime.
pub fn slack_ingress_config(ingress: &GatewayIngressConfig) -> GatewayIngressConfig {
    GatewayIngressConfig {
        bindings: ingress
            .bindings
            .iter()
            .filter(|binding| binding.integration.source() == "slack")
            .cloned()
            .collect(),
    }
}

/// Resolves the connector workload recorded in configuration through the
/// tenant's current membership and Board grants.
#[derive(Clone)]
pub struct AuthorityGatewayIdentity {
    gateway: Gateway,
}

impl AuthorityGatewayIdentity {
    pub fn new(gateway: Gateway) -> Self {
        Self { gateway }
    }
}

/// Starts one configured runtime for each registered gateway source.
pub async fn start_sources(
    gateway: Arc<Gateway>,
    config: GatewayIngressConfig,
    slack: SlackSourceConfig,
) -> Result<Vec<GatewayIngressHandle>> {
    let mut sources = BTreeMap::<String, Vec<GatewayStreamBinding>>::new();
    for binding in config.bindings {
        sources
            .entry(binding.integration.source().to_owned())
            .or_default()
            .push(binding);
    }

    let mut handles = Vec::new();
    for (source, bindings) in sources {
        let config = GatewayIngressConfig { bindings };
        match source.as_str() {
            "github" => handles.push(Box::pin(github::start(gateway.clone(), config)).await?),
            "slack" => {
                let identity = AuthorityGatewayIdentity::new(gateway.as_ref().clone());
                handles.push(
                    Box::pin(
                        GatewayIngress::new(
                            gateway.store.clone(),
                            config,
                            SlackTranslator::new(slack.clone()),
                            SlackExecutor,
                            identity,
                        )
                        .start(),
                    )
                    .await?,
                );
            }
            _ => {
                tracing::warn!(
                    source = %source,
                    bindings = config.bindings.len(),
                    "gateway ingress source is not registered; skipping"
                );
            }
        }
    }
    Ok(handles)
}

#[async_trait::async_trait]
impl GatewayIdentityResolver for AuthorityGatewayIdentity {
    async fn resolve(
        &self,
        binding: &GatewayStreamBinding,
        board: &str,
    ) -> Result<Option<board_runtime::access::Caller>, GatewayFailure> {
        let caller = self
            .gateway
            .auth
            .assignment_identity(&self.gateway.store, board, binding.connector_workload_id.as_str())
            .await
            .map_err(GatewayFailure::retry)?;
        Ok(caller
            .filter(|caller| caller.access.principal == Principal::Workload(binding.connector_workload_id.clone())))
    }
}

#[cfg(test)]
mod tests;
