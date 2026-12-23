// Deep futures overflow 2 MiB tokio worker stacks in debug builds (#2541): box them.
#![cfg_attr(not(test), deny(clippy::large_futures))]
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
use std::env;
use std::sync::Arc;
use std::time::Duration;

use a2a_auth_callout::credentials::oidc::OidcRoots;
use anyhow::{Context, Result};
use board_runtime::{Store, tasks::TaskQueue};
use board_server::{
    Gateway, VercelBindings, VercelHttpWakeDelivery, VercelSlackSources, VercelWakeCredential,
    auth::{SpiceDbRoots, TenantAuthority, accepted_audiences},
    nats_connection::BoardNatsConnection,
    sign_in::{BrowserAccess, BrowserRoutes, PreparedSignIn},
};
use clap::Parser;
use serde::Deserialize;
use trogon_dashboard_auth::features::DashboardFeatures;
use trogon_std::env::{ReadEnv, SystemEnv, non_blank_var};
use trogon_std::http::RpcListener;

fn required(env: &impl ReadEnv, name: &str) -> Result<String> {
    env.var(name).with_context(|| format!("missing {name}"))
}

mod claim_retention;
mod constants;
mod dashboard_config;
mod store_routes;
mod transfer_worker;
use constants::{
    OIDC_CA_FILE, SPICEDB_CA_FILE, TASK_CLAIM_RETENTION_SECS, VERCEL_WAKE_API_TOKEN, VERCEL_WAKE_PROJECTS,
};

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
    let features = dashboard_config::Args::parse().features().await?;
    let env = SystemEnv;
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let metrics = board_server::telemetry::init_metrics_with_env(&env)?;
    let nats = BoardNatsConnection::from_env(&env)?;
    let supervision_writes = non_blank_var(&env, constants::SUPERVISION_WRITES)
        .map(|value| value.parse::<bool>())
        .transpose()
        .context("BOARD_SUPERVISION_WRITES must be true or false")?
        .unwrap_or(false);
    let live_run_details = non_blank_var(&env, constants::LIVE_RUN_DETAILS)
        .map(|value| value.parse::<bool>())
        .transpose()
        .context("BOARD_LIVE_RUN_DETAILS must be true or false")?
        .unwrap_or(false);
    let addr = env.var("BOARD_LISTEN").unwrap_or_else(|_| "127.0.0.1:8080".to_owned());
    let socket = tokio::net::TcpListener::bind(addr).await?;
    let listener = RpcListener::default();
    let server = listener.clone().serve(socket, trogon_std::signal::shutdown_signal());
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let mut local_worker = None;
    let application = async {
        let nc = trogon_nats::connect_or_fail(&nats.nats_config(), trogon_nats::constants::DEFAULT_TIMEOUT).await?;
        let store = Store::open(async_nats::jetstream::new(nc.clone()))
            .await?
            .with_supervision_writes(supervision_writes)
            .with_live_run_details(live_run_details);
        local_worker = Some(tokio::spawn(transfer_worker::run(store.clone(), stopped)));
        Box::pin(serve(store, nc, env, features, listener)).await
    };
    let result = tokio::select! {
        biased;
        result = server => result.map_err(anyhow::Error::from),
        result = Box::pin(application) => result,
    };
    let _ = stop.send(());
    if let Some(worker) = local_worker {
        worker.await?;
    }
    if let Some(metrics) = metrics {
        metrics.shutdown()?;
    }
    result
}

async fn serve(
    store: Store,
    nc: async_nats::Client,
    env: SystemEnv,
    features: DashboardFeatures,
    listener: RpcListener,
) -> Result<()> {
    let browser_access = BrowserAccess::deployment(&env, &features)?;
    let audience = required(&env, "BOARD_OIDC_AUDIENCE")?;
    let issuer = required(&env, "BOARD_OIDC_ISSUER")?;
    let public_authentication = match &browser_access {
        BrowserAccess::SignIn(config) => Some(
            config
                .dashboard_authentication(&issuer)
                .context("shared dashboard authentication contract")?
                .public_view(),
        ),
        BrowserAccess::TrustedProxy(config) => Some(config.public_view()),
        BrowserAccess::WithoutSignIn(_) => None,
    };
    let store = store.with_parent(required(&env, "BOARD_TENANT")?);
    let accepted_audiences = accepted_audiences(
        &audience,
        non_blank_var(&env, constants::OIDC_ACCEPTED_AUDIENCES).as_deref(),
    )
    .context("BOARD_OIDC_AUDIENCE and BOARD_OIDC_ACCEPTED_AUDIENCES")?;
    let issuer_roots = match non_blank_var(&env, OIDC_CA_FILE) {
        Some(path) => {
            let pem = tokio::fs::read(&path)
                .await
                .with_context(|| format!("read {OIDC_CA_FILE} at {path}"))?;
            OidcRoots::from_pem(&pem).with_context(|| format!("parse {OIDC_CA_FILE}"))?
        }
        None => OidcRoots::default(),
    };
    let authority = TenantAuthority::discover_accepting(
        &issuer,
        &issuer_roots,
        accepted_audiences,
        &required(&env, "BOARD_TENANT")?,
        &required(&env, "BOARD_SPICEDB_ENDPOINT")?,
        required(&env, "BOARD_SPICEDB_TOKEN")?,
    )
    .await?;
    let authority = match non_blank_var(&env, SPICEDB_CA_FILE) {
        Some(path) => {
            let pem = tokio::fs::read(&path)
                .await
                .with_context(|| format!("read {SPICEDB_CA_FILE} at {path}"))?;
            authority
                .with_spicedb_roots(SpiceDbRoots::from_pem(&pem).with_context(|| format!("parse {SPICEDB_CA_FILE}"))?)?
        }
        None => authority,
    };
    let authority = match env.var("BOARD_GITHUB_OIDC_AUDIENCE") {
        Ok(audience) => authority.discover_github(&audience).await?,
        Err(env::VarError::NotPresent) => authority,
        Err(error) => return Err(error.into()),
    };
    // NATS and background workers keep their workload credentials even behind an OIDC ingress.
    let service_authority = matches!(browser_access, BrowserAccess::TrustedProxy(_)).then(|| authority.clone());
    let (authority, browser_routes) = match browser_access {
        BrowserAccess::SignIn(config) => {
            // Bad settings or an unreadable secret stop startup here. Reaching the IdP and the session buckets does
            // not: that runs in the background, and the bearer API serves while sign-in is pending.
            let prepared = PreparedSignIn::prepare(config, &issuer, issuer_roots, &required(&env, "BOARD_TENANT")?)
                .await
                .context("browser sign-in setup")?;
            let sign_in = prepared.readiness();
            tokio::spawn(prepared.run(async_nats::jetstream::new(nc.clone()), sign_in.clone()));
            (
                authority.with_browser_sign_in(sign_in.clone()),
                BrowserRoutes::SignIn(sign_in),
            )
        }
        BrowserAccess::TrustedProxy(config) => authority.with_trusted_proxy(&config)?,
        BrowserAccess::WithoutSignIn(token_entry) => (authority, BrowserRoutes::WithoutSignIn(token_entry)),
    };
    store.provision_starter_definitions().await?;
    let store = Box::pin(store_routes::configure(store, &env))
        .await
        .inspect_err(|error| {
            tracing::error!(%error, "Board peer configuration failed during gateway startup");
        })?;
    let gateway_ingress = board_server::gateway_ingress::config_from_env(&env)?;
    let slack_config = board_server::gateway_ingress::slack_config_from_env(&env)?;
    board_server::gateway_ingress::validate_slack_config(&gateway_ingress, &slack_config)?;
    let slack_sources = VercelSlackSources::from_ingress(&gateway_ingress, &slack_config);
    if !gateway_ingress.is_empty() {
        tracing::info!(
            bindings = gateway_ingress.bindings.len(),
            "gateway ingress bindings loaded"
        );
    }
    let queue = TaskQueue::open(&store).await?;
    let claim_retention = claim_retention::window(env.var(TASK_CLAIM_RETENTION_SECS))?;
    let reactors = Box::pin(board_server::reactors::Reactors::open_with_env(&store, &env)).await?;
    let http_gateway = Arc::new(Gateway {
        store: store.clone(),
        auth: Arc::new(authority),
    });
    let gateway = match service_authority {
        Some(auth) => Arc::new(Gateway {
            store: store.clone(),
            auth: Arc::new(auth),
        }),
        None => http_gateway.clone(),
    };
    let _micro = gateway.micro(&nc).await?;
    let gateway_ingress_handles = Box::pin(board_server::gateway_ingress::start_sources(
        gateway.clone(),
        gateway_ingress,
        slack_config,
    ))
    .await?;
    if !gateway_ingress_handles.is_empty() {
        tracing::info!(
            sources = gateway_ingress_handles.len(),
            "gateway ingress sources started"
        );
    }
    let wake_config = WakeConfig::read(&env)?;
    let compat_board = env.var("BOARD_VERCEL_COMPAT_BOARD");
    let (router, wakes) = match (compat_board, env.var("BOARD_VERCEL_COMPAT_URL")) {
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
                slack_sources,
            };
            let url = url.parse()?;
            match wake_config {
                Some(wake_config) => {
                    let team = team
                        .as_deref()
                        .context("BOARD_VERCEL_COMPAT_TEAM is required for Vercel watcher wakes")?;
                    let delivery = wake_config.into_delivery(&env, team, &bindings)?;
                    let (router, wakes) = http_gateway.router_with_vercel_wakes(
                        &board,
                        url,
                        &audience,
                        team,
                        bindings,
                        Arc::new(delivery),
                    )?;
                    (router, Some(wakes))
                }
                None => (
                    http_gateway.router_with_vercel_config(&board, url, &audience, team.as_deref(), bindings)?,
                    None,
                ),
            }
        }
        (Err(env::VarError::NotPresent), Err(env::VarError::NotPresent)) if wake_config.is_none() => {
            (http_gateway.router(), None)
        }
        _ => {
            anyhow::bail!("BOARD_VERCEL_COMPAT_BOARD and BOARD_VERCEL_COMPAT_URL must both be set")
        }
    };
    listener.publish(browser_routes.mount(router, public_authentication, &features));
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
    let claim_retention_worker = claim_retention::run(&queue, claim_retention);
    let wake_worker = async {
        let Some(wakes) = wakes else {
            return std::future::pending().await;
        };
        let mut clock = tokio::time::interval(Duration::from_secs(1));
        clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            clock.tick().await;
            if let Err(error) = Box::pin(wakes.tick()).await {
                tracing::warn!(%error, "Vercel watcher wake delivery will retry");
            }
        }
    };
    let gateway_ingress_worker = async {
        let waits = gateway_ingress_handles.into_iter().map(|mut handle| async move {
            if let Err(error) = handle.wait().await {
                tracing::warn!(%error, "gateway ingress stopped");
            }
        });
        futures_util::future::join_all(waits).await;
        std::future::pending::<()>().await
    };
    tokio::select! {
        ()=worker=>{},
        ()=transfer_worker=>{},
        ()=claim_retention_worker=>{},
        ()=wake_worker=>{},
        ()=gateway_ingress_worker=>{},
    }
    Ok(())
}
