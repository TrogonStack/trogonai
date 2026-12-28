mod console;

use std::{net::SocketAddr, num::NonZeroU32, sync::Arc, time::Duration};

use anyhow::{Result, ensure};
use async_nats::jetstream;
use clap::Parser;
use tokio::net::TcpListener;
use trogon_dashboard_auth::{DashboardAuthentication, proxy::TrustedProxy};
use trogon_nats::{NatsAuth, NatsConfig, NatsToken, connect_or_fail, tls::NatsTls};
use trogon_session_plan::{AgentRevisionHistoryConfig, AgentRevisionReader};
use trogon_std::env::SystemEnv;
use trogon_team_nats::{
    LiveTeamHierarchy, ProjectAgentDirectory, ProjectTeamPolicy, TeamJetStreamStore, TeamStoreConfig,
};
use trogon_team_rpc::serve_team_rpc;
use trogon_team_service::TeamService;
use trogonai_proto::teams::{ProjectId, TenantId};

type Membership = TeamService<TeamJetStreamStore, ProjectTeamPolicy<LiveTeamHierarchy>, ProjectAgentDirectory>;

/// Serve one tenant's project-scoped Team RPCs and the Console's read-only roster.
#[derive(Parser)]
struct Options {
    #[arg(long)]
    tenant: String,
    #[arg(long)]
    project: String,
    #[arg(long)]
    agent_stream: String,
    #[arg(long)]
    agent_prefix: String,
    #[arg(long)]
    agent_minimum_replicas: usize,
    /// Capacity of each Team storage resource.
    #[arg(long)]
    max_bytes: NonZeroU32,
    /// Console upstream address on loopback.
    #[arg(long)]
    listen: SocketAddr,
    #[arg(long)]
    issuer: String,
    #[arg(long)]
    audience: String,
    #[arg(long)]
    origin: String,
}

async fn open(
    js: jetstream::Context,
    tenant: TenantId,
    project: ProjectId,
    registry: AgentRevisionHistoryConfig,
    capacity: NonZeroU32,
) -> Result<Arc<Membership>> {
    let hierarchy = LiveTeamHierarchy::open(&js, tenant.clone(), project.clone()).await?;
    let policy = ProjectTeamPolicy::open(tenant.clone(), &js, hierarchy).await?;
    let reader = AgentRevisionReader::open(js.clone(), registry).await?;
    let directory = ProjectAgentDirectory::new(tenant.clone(), project, reader)?;
    let store = TeamJetStreamStore::open(js, &TeamStoreConfig::new(tenant, capacity)?).await?;
    Ok(Arc::new(TeamService::new(store, policy, directory)))
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = Options::parse();
    ensure!(options.listen.ip().is_loopback(), "Console listener requires loopback");
    ensure!(!options.project.is_empty(), "a Project is required");
    NatsToken::new(&options.tenant)?;
    let registry = AgentRevisionHistoryConfig::new(
        options.agent_stream,
        options.agent_prefix,
        options.agent_minimum_replicas,
    )?;
    let config = NatsConfig::from_env(&SystemEnv);
    ensure!(
        matches!(config.tls, Ok(NatsTls::Enabled { .. })),
        "Team RPC requires NATS TLS"
    );
    ensure!(
        !matches!(config.auth, NatsAuth::None)
            || matches!(
                config.tls,
                Ok(NatsTls::Enabled {
                    client_cert: Some(_),
                    ..
                })
            ),
        "Team RPC requires NATS credentials or a client certificate"
    );
    let auth = DashboardAuthentication::trusted_proxy(
        "teams",
        "trusted-proxy",
        options.issuer,
        options.audience,
        options.origin.clone(),
    )?;
    let proxy = TrustedProxy::discover(&auth, &options.tenant).await?;
    let tenant = TenantId { value: options.tenant };
    let project = ProjectId { value: options.project };
    let listener = TcpListener::bind(options.listen).await?;
    let client = connect_or_fail(&config, Duration::from_secs(10))
        .await
        .map_err(|_| anyhow::anyhow!("cannot connect to Team storage"))?;
    let service = open(
        jetstream::new(client.clone()),
        tenant.clone(),
        project,
        registry,
        options.max_bytes,
    )
    .await?;
    let router = console::router(service.clone(), proxy, options.origin, tenant.clone());
    let registration = serve_team_rpc(&client, tenant, service).await?;
    let result = axum::serve(listener, router)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await;
    registration
        .stop()
        .await
        .map_err(|_| anyhow::anyhow!("cannot stop Team RPC"))?;
    client.drain().await?;
    Ok(result?)
}
