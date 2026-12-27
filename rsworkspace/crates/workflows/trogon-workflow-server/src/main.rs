#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

mod catalog;
mod engine;
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        constant_outside_constants_module,
        reason = "The generated service declares method specifications next to the RPC handlers."
    )
)]
mod generated;
mod rpc;

use anyhow::{Result, ensure};
use api::WorkflowManagementServiceExt;
use clap::Parser;
use generated::trogonai::workflow_management::v1alpha1 as api;
use serde::Deserialize;
use std::{collections::BTreeMap, io::Write, net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};
use trogon_dashboard_auth::{DashboardAuthentication, proxy::TrustedProxy};
use trogon_nats::{NatsConfig, connect_or_fail, jetstream::ClaimBucket};
use trogon_std::env::{ReadEnv, SystemEnv};
use trogon_workflows::{host::Host, stream};

#[derive(Parser)]
struct Options {
    #[arg(long)]
    config: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    tenant: String,
    state: PathBuf,
    agent_binary: PathBuf,
    agents: Host,
    listen: SocketAddr,
    issuer: String,
    audience: String,
    origin: String,
    members: BTreeMap<String, rpc::Role>,
    subscription: Option<Subscription>,
    github: Option<engine::GitHubSettings>,
    #[serde(default)]
    watch_commands: engine::Commands,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Subscription {
    stream: String,
    consumer: String,
    subject: String,
    claim_bucket: Option<String>,
}

async fn ingress(engine: Arc<engine::Engine>, subscription: Option<Subscription>, env: &impl ReadEnv) -> Result<()> {
    let Some(s) = subscription else {
        return std::future::pending().await;
    };
    loop {
        let result = consume(&engine, &s, env).await;
        if result.is_err() {
            let _ = writeln!(
                std::io::stderr(),
                "Workflow subscription unavailable. Retrying in 5 seconds."
            );
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        }
        return result;
    }
}

async fn consume(engine: &engine::Engine, s: &Subscription, env: &impl ReadEnv) -> Result<()> {
    let client = connect_or_fail(&NatsConfig::from_env(env), Duration::from_secs(10)).await?;
    let js = async_nats::jetstream::new(client);
    let subscription = stream::Subscription {
        stream: &s.stream,
        consumer: &s.consumer,
        subject: &s.subject,
        claim_bucket: s.claim_bucket.as_deref().map(ClaimBucket::new).transpose()?,
    };
    stream::consume(
        &js,
        subscription,
        engine.connector.as_ref(),
        |event| engine.deliver(event),
        false,
    )
    .await
}

async fn worker(engine: Arc<engine::Engine>) -> Result<()> {
    loop {
        let worker = engine.clone();
        if !tokio::task::spawn_blocking(move || worker.tick()).await?? {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let config: Settings = serde_json::from_slice(&std::fs::read(Options::parse().config)?)
        .map_err(|_| anyhow::anyhow!("invalid workflow server configuration"))?;
    ensure!(
        config.listen.ip().is_loopback() && !config.members.is_empty(),
        "bind to loopback and configure tenant members"
    );
    ensure!(
        config.agent_binary.is_absolute() && config.agent_binary.is_file(),
        "provide an absolute agent binary path"
    );
    let auth = DashboardAuthentication::trusted_proxy(
        "workflows",
        "trusted-proxy",
        config.issuer,
        config.audience,
        config.origin.clone(),
    )?;
    let proxy = TrustedProxy::discover(&auth, &config.tenant).await?;
    let engine = Arc::new(
        engine::Engine::open(
            &config.state,
            &config.tenant,
            config.agents,
            config.agent_binary,
            config.github,
        )?
        .with_commands(config.watch_commands)?,
    );
    let gateway = Arc::new(rpc::Gateway {
        engine: engine.clone(),
        proxy,
        origin: config.origin,
        members: config.members,
    });
    let app = router(gateway);
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    tokio::select! {
        result=axum::serve(listener,app)=>Ok(result?),
        result=worker(engine.clone())=>result,
        result=engine.poll_watches()=>result,
        result=ingress(engine.clone(),config.subscription,&SystemEnv)=>result,
    }
}

fn router(gateway: Arc<rpc::Gateway>) -> axum::Router {
    let rpc = gateway.register(connectrpc::Router::new());
    axum::Router::new().route_service(
        &format!("/{}/{{method}}", api::WORKFLOW_MANAGEMENT_SERVICE_SERVICE_NAME),
        rpc.into_axum_service(),
    )
}
