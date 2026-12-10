#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
use std::env;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use board_runtime::gateway_ingress::{
    GatewayIngress,
    slack::{SlackExecutor, SlackTranslator},
};
use board_runtime::{Store, tasks::TaskQueue};
use board_server::{Gateway, VercelBindings, VercelHttpWakeDelivery, VercelWakeCredential, auth::TenantAuthority};
use serde::Deserialize;
use trogon_std::env::{ReadEnv, SystemEnv};

fn required(env: &impl ReadEnv, name: &str) -> Result<String> {
    env.var(name).with_context(|| format!("missing {name}"))
}

mod constants;
mod store_routes;
mod transfer_worker;
use constants::{VERCEL_WAKE_API_TOKEN, VERCEL_WAKE_PROJECTS};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WakeProject {
    project_id: String,
    protection_secret_env: String,
    production_alias: Option<String>,
}

struct WakeConfig {
    api_token: String,
    projects: Vec<WakeProject>,
}

impl WakeConfig {
    fn read(env: &impl ReadEnv) -> Result<Option<Self>> {
        let read = |name: &str| match env.var(name) {
            Ok(value) => Ok(Some(value)),
            Err(env::VarError::NotPresent) => Ok(None),
            Err(env::VarError::NotUnicode(_)) => anyhow::bail!("invalid {name}"),
        };
        match (read(VERCEL_WAKE_API_TOKEN)?, read(VERCEL_WAKE_PROJECTS)?) {
            (None, None) => Ok(None),
            (Some(api_token), Some(projects)) => {
                let projects =
                    serde_json::from_str(&projects).map_err(|_| anyhow::anyhow!("invalid {VERCEL_WAKE_PROJECTS}"))?;
                Ok(Some(Self { api_token, projects }))
            }
            _ => {
                anyhow::bail!("{VERCEL_WAKE_API_TOKEN} and {VERCEL_WAKE_PROJECTS} must both be set")
            }
        }
    }

    fn into_delivery(
        self,
        env: &impl ReadEnv,
        team_id: &str,
        bindings: &VercelBindings,
    ) -> Result<VercelHttpWakeDelivery> {
        let credentials = self
            .projects
            .into_iter()
            .map(|project| {
                anyhow::ensure!(
                    bindings
                        .projects
                        .iter()
                        .any(|binding| binding.project_id == project.project_id),
                    "{VERCEL_WAKE_PROJECTS} must reference configured Vercel compatibility projects"
                );
                let protection_secret = env.var(&project.protection_secret_env).map_err(|_| {
                    anyhow::anyhow!("missing or invalid protectionSecretEnv referenced by {VERCEL_WAKE_PROJECTS}")
                })?;
                Ok(VercelWakeCredential {
                    team_id: team_id.to_owned(),
                    project_id: project.project_id,
                    protection_secret,
                    production_alias: project.production_alias,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        VercelHttpWakeDelivery::new(self.api_token, credentials)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let env = SystemEnv;
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let metrics = board_server::telemetry::init_metrics_with_env(&env)?;
    let options = async_nats::ConnectOptions::with_credentials_file(required(&env, "BOARD_NATS_CREDS")?).await?;
    let nc = options.connect(required(&env, "BOARD_NATS_URL")?).await?;
    let store = Store::open(async_nats::jetstream::new(nc.clone())).await?;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let local_worker = tokio::spawn(transfer_worker::run(store.clone(), stopped));
    let result = serve(store, nc, env).await;
    let _ = stop.send(());
    local_worker.await?;
    if let Some(metrics) = metrics {
        metrics.shutdown()?;
    }
    result
}

async fn serve(store: Store, nc: async_nats::Client, env: SystemEnv) -> Result<()> {
    let audience = required(&env, "BOARD_OIDC_AUDIENCE")?;
    let authority = TenantAuthority::discover(
        &required(&env, "BOARD_OIDC_ISSUER")?,
        &audience,
        &required(&env, "BOARD_TENANT")?,
        &required(&env, "BOARD_SPICEDB_ENDPOINT")?,
        required(&env, "BOARD_SPICEDB_TOKEN")?,
    )
    .await?;
    let authority = match env.var("BOARD_GITHUB_OIDC_AUDIENCE") {
        Ok(audience) => authority.discover_github(&audience).await?,
        Err(env::VarError::NotPresent) => authority,
        Err(error) => return Err(error.into()),
    };
    store.provision_starter_definitions().await?;
    let store = store_routes::configure(store, &env).await.inspect_err(|error| {
        tracing::error!(%error, "Board peer configuration failed during gateway startup");
    })?;
    let gateway_ingress = board_server::gateway_ingress::config_from_env(&env)?;
    let slack_config = board_server::gateway_ingress::slack_config_from_env(&env)?;
    board_server::gateway_ingress::validate_slack_config(&gateway_ingress, &slack_config)?;
    let slack_ingress = board_server::gateway_ingress::slack_ingress_config(&gateway_ingress);
    if !gateway_ingress.is_empty() {
        tracing::info!(
            bindings = gateway_ingress.bindings.len(),
            "gateway ingress bindings loaded"
        );
    }
    if slack_ingress.bindings.len() != gateway_ingress.bindings.len() {
        tracing::warn!(
            bindings = gateway_ingress.bindings.len() - slack_ingress.bindings.len(),
            "gateway ingress bindings have no registered source runtime"
        );
    }
    let queue = TaskQueue::open(&store).await?;
    let reactors = board_server::reactors::Reactors::open_with_env(&store, &env).await?;
    let gateway = Arc::new(Gateway {
        store: store.clone(),
        auth: Arc::new(authority),
    });
    let gateway_ingress_handle = if slack_ingress.is_empty() {
        None
    } else {
        let identity = board_server::gateway_ingress::AuthorityGatewayIdentity::new(gateway.as_ref().clone());
        Some(
            GatewayIngress::new(
                store.clone(),
                slack_ingress,
                SlackTranslator::new(slack_config),
                SlackExecutor,
                identity,
            )
            .start()
            .await?,
        )
    };
    let _micro = gateway.micro(&nc).await?;
    let wake_config = WakeConfig::read(&env)?;
    let compat_board = env.var("BOARD_VERCEL_COMPAT_BOARD");
    let (router, wakes) = match (compat_board.clone(), env.var("BOARD_VERCEL_COMPAT_URL")) {
        (Ok(board), Ok(url)) => {
            let team = match env.var("BOARD_VERCEL_COMPAT_TEAM") {
                Ok(team) => Some(team),
                Err(env::VarError::NotPresent) => None,
                Err(error) => return Err(error.into()),
            };
            let apps = match env.var("BOARD_VERCEL_COMPAT_APPS") {
                Ok(apps) => serde_json::from_str(&apps).context("invalid BOARD_VERCEL_COMPAT_APPS")?,
                Err(env::VarError::NotPresent) => Vec::new(),
                Err(error) => return Err(error.into()),
            };
            let projects = match env.var("BOARD_VERCEL_COMPAT_PROJECTS") {
                Ok(projects) => serde_json::from_str(&projects).context("invalid BOARD_VERCEL_COMPAT_PROJECTS")?,
                Err(env::VarError::NotPresent) => Vec::new(),
                Err(error) => return Err(error.into()),
            };
            let users = match env.var("BOARD_VERCEL_COMPAT_USERS") {
                Ok(users) => serde_json::from_str(&users).context("invalid BOARD_VERCEL_COMPAT_USERS")?,
                Err(env::VarError::NotPresent) => Vec::new(),
                Err(error) => return Err(error.into()),
            };
            let repositories = match env.var("BOARD_VERCEL_COMPAT_REPOSITORIES") {
                Ok(repositories) => {
                    serde_json::from_str(&repositories).context("invalid BOARD_VERCEL_COMPAT_REPOSITORIES")?
                }
                Err(env::VarError::NotPresent) => Vec::new(),
                Err(error) => return Err(error.into()),
            };
            let bindings = VercelBindings {
                apps,
                projects,
                users,
                repositories,
            };
            let url = url.parse()?;
            match wake_config {
                Some(wake_config) => {
                    let team = team
                        .as_deref()
                        .context("BOARD_VERCEL_COMPAT_TEAM is required for Vercel watcher wakes")?;
                    let delivery = wake_config.into_delivery(&env, team, &bindings)?;
                    let (router, wakes) =
                        gateway.router_with_vercel_wakes(&board, url, &audience, team, bindings, Arc::new(delivery))?;
                    (router, Some(wakes))
                }
                None => (
                    gateway.router_with_vercel_config(&board, url, &audience, team.as_deref(), bindings)?,
                    None,
                ),
            }
        }
        (Err(env::VarError::NotPresent), Err(env::VarError::NotPresent)) if wake_config.is_none() => {
            (gateway.router(), None)
        }
        _ => {
            anyhow::bail!("BOARD_VERCEL_COMPAT_BOARD and BOARD_VERCEL_COMPAT_URL must both be set")
        }
    };
    let addr = env.var("BOARD_LISTEN").unwrap_or_else(|_| "127.0.0.1:8080".to_owned());
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let worker = async {
        let mut clock = tokio::time::interval(Duration::from_secs(1));
        clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            clock.tick().await;
            let (tasks, delivery) = tokio::join!(queue.tick_tenant(), reactors.reconcile(&gateway));
            if let Err(error) = delivery {
                tracing::warn!(%error,"delivery reconciliation will retry");
            }
            if let Err(e) = tasks {
                tracing::warn!(error=%e,"task reconciliation will retry");
            }
        }
    };
    let transfer_worker = async {
        let mut clock = tokio::time::interval(Duration::from_secs(10));
        clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            clock.tick().await;
            if let Err(error) = store.reconcile_issue_transfers().await {
                tracing::warn!(%error, "issue transfer reconciliation will retry");
            }
        }
    };
    let wake_worker = async {
        let Some(wakes) = wakes else {
            return std::future::pending().await;
        };
        let mut clock = tokio::time::interval(Duration::from_secs(1));
        clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            clock.tick().await;
            if let Err(error) = wakes.tick().await {
                tracing::warn!(%error, "Vercel watcher wake delivery will retry");
            }
        }
    };
    let slack_worker = async {
        let Ok(board) = compat_board else {
            return std::future::pending().await;
        };
        let mut clock = tokio::time::interval(Duration::from_secs(1));
        clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            clock.tick().await;
            if let Err(error) = gateway.tick_slack_replies(&board).await {
                tracing::warn!(%error, "Slack reply import will retry");
            }
        }
    };
    let gateway_ingress_worker = async {
        match gateway_ingress_handle {
            Some(mut handle) => {
                if let Err(error) = handle.wait().await {
                    tracing::warn!(%error, "gateway ingress stopped");
                }
                std::future::pending::<()>().await
            }
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        result=axum::serve(listener,router).with_graceful_shutdown(trogon_std::signal::shutdown_signal())=>result?,
        ()=worker=>{},
        ()=transfer_worker=>{},
        ()=wake_worker=>{},
        ()=slack_worker=>{},
        ()=gateway_ingress_worker=>{},
    }
    Ok(())
}
