use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use tokio_util::sync::CancellationToken;
use trogon_std::env::ReadEnv;

use super::broker_services::BrokerServices;
use super::serve_error::ServeError;
use crate::cli::Cli;
use crate::core::BrokerCore;
use crate::git_relay_service::GitRelayService;

pub(super) async fn attach(
    broker: BrokerCore,
    cli: &Cli,
    env: &impl ReadEnv,
    services: &BrokerServices,
    shutdown: &CancellationToken,
) -> Result<(BrokerCore, Option<Arc<GitRelayService>>), ServeError> {
    let Some(config) = env.var_os("SANDBOX_GIT_RELAY_CONFIG") else {
        return Ok((broker, None));
    };
    let relay = open(Path::new(&config), cli, env, services, shutdown)
        .await
        .map_err(ServeError::opening("Git relay configuration"))?;
    let relay = Arc::new(relay);
    Ok((broker.with_git_relay(relay.clone()), Some(relay)))
}

async fn open(
    config: &Path,
    cli: &Cli,
    env: &impl ReadEnv,
    services: &BrokerServices,
    shutdown: &CancellationToken,
) -> Result<GitRelayService> {
    ensure!(
        cli.authz_enforce && !cli.allow_unsigned_dispatch && services.committed_policies.is_some(),
        "Git relay requires tenant authorization, signed dispatch and durable credential policy"
    );
    let key = env.var("SANDBOX_KMS_KEY").context("read SANDBOX_KMS_KEY")?.parse()?;
    GitRelayService::open(config, &services.jetstream, key, shutdown.child_token()).await
}
