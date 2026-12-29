mod check;
mod console;
mod handoff;

use std::{io::Write, net::SocketAddr, num::NonZeroU32, sync::Arc};

use a2a_auth_callout::credentials::oidc::OidcRoots;
use anyhow::{Result, ensure};
use async_nats::jetstream;
use clap::Parser;
use tokio::net::TcpListener;
use tracing_subscriber::{Layer as _, layer::SubscriberExt as _, util::SubscriberInitExt as _};
use trogon_dashboard_auth::{DashboardAuthentication, proxy::TrustedProxy};
use trogon_nats::NatsToken;
use trogon_session_plan::{AgentConfigurationArtifactStoreConfig, AgentRevisionHistoryConfig, AgentRevisionReader};
use trogon_std::env::{ReadEnv, SystemEnv};
use trogon_team_nats::{
    LiveTeamHierarchy, ProjectAgentDirectory, ProjectTeamPolicy, TeamJetStreamStore, TeamStoreConfig,
};
use trogon_team_rpc::{authenticated_client, serve_team_rpc};
use trogon_team_service::TeamService;
use trogonai_proto::teams::{ProjectId, TenantId};

type Membership = TeamService<TeamJetStreamStore, ProjectTeamPolicy<LiveTeamHierarchy>, ProjectAgentDirectory>;

/// Serve Team RPCs and optional managed Peer delivery for a single Project.
///
/// To probe an existing host, use trogon-team-rpc check --listen 127.0.0.1:8187.
#[derive(Parser)]
struct Options {
    #[arg(long)]
    tenant: String,
    /// Require managed Session authority and enable peer handoff and operator controls.
    #[arg(long)]
    managed_peers: bool,
    /// Emit only confirmed Peer append and Work completion stages on stderr.
    #[arg(long, requires = "managed_peers")]
    trace_handoffs: bool,
    /// Require assignment-backed Session bindings and deny legacy v1 owners.
    #[arg(long, requires = "managed_peers")]
    require_session_assignments: bool,
    /// Require assignment, independent ACP provisioning and a current Team directory entry.
    #[arg(long, requires = "managed_peers")]
    require_runtime_inventory: bool,
    /// Enable role claims and review jobs with a provisioned Team role authority.
    #[arg(long, requires = "managed_peers")]
    managed_work: bool,
    /// Bound managed Work admission by a live independent role-policy grant.
    #[arg(long, requires = "managed_work")]
    require_role_policy: bool,
    /// Require a live Team policy for Work units, claims and private role delegations.
    #[arg(long, requires = "managed_work")]
    team_work_limits: bool,
    /// Require a version 2 or later Team policy for new named direct messages.
    #[arg(long, requires = "team_work_limits")]
    team_direct_limits: bool,
    /// Limit pending automatic handoffs per recipient Agent across Sessions.
    #[arg(long, requires = "team_work_limits")]
    team_handoff_limits: bool,
    /// Require a signed administrator decision before each additional automatic turn on a message.
    #[arg(long, requires = "managed_peers")]
    require_turn_retry_approval: bool,
    /// Allow Project administrators to inspect, reduce and revoke existing role grants.
    #[arg(long, requires = "managed_work")]
    manage_role_grants: bool,
    /// Expose CreateTeam, AddMember and RemoveMember on the signed Console endpoint.
    #[arg(long)]
    manage_team_membership: bool,
    /// Apply preauthorized, revision-bound policies to private role offers.
    #[arg(long, requires = "managed_work")]
    automatic_private_offers: bool,
    /// Enable opt-in TeamInputService for protected session review choices.
    #[arg(long, requires = "managed_peers")]
    session_input: bool,
    /// Enable opt-in TeamToolPermissionService for one-use Session tool decisions.
    /// Requires managed peers with live runtime inventory. Never implied by review focus.
    #[arg(long, requires = "require_runtime_inventory")]
    session_tool_permissions: bool,
    /// JetStream stream that stores digest-addressed Agent configuration artifacts.
    #[arg(long, requires = "managed_work", required_if_eq("managed_work", "true"))]
    agent_configuration_stream: Option<String>,
    /// Subject prefix for Agent configuration artifact messages.
    #[arg(long, requires = "managed_work", required_if_eq("managed_work", "true"))]
    agent_configuration_prefix: Option<String>,
    /// Minimum JetStream replicas for the Agent configuration artifact stream.
    #[arg(long, requires = "managed_work", required_if_eq("managed_work", "true"))]
    agent_configuration_minimum_replicas: Option<usize>,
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

// Keep the optional stores and their startup futures out of the main
// future. The packaged host must start on the process default stack.
async fn open_peers(
    options: &Options,
    js: &jetstream::Context,
    tenant: &TenantId,
    project: &ProjectId,
    registry: &AgentRevisionHistoryConfig,
) -> Result<Arc<handoff::Host>> {
    let host = Box::pin(handoff::Host::open(
        js.clone(),
        tenant.clone(),
        project.clone(),
        registry.clone(),
        options.max_bytes,
        handoff::vault_key(&SystemEnv)?,
    ))
    .await?;
    let host = if options.require_runtime_inventory {
        host.with_required_runtime_inventory().await?
    } else if options.require_session_assignments {
        host.with_required_session_assignments()
    } else {
        host
    };
    let host = if options.require_turn_retry_approval {
        host.with_turn_retry_approval()
    } else {
        host
    };
    let host = if options.managed_work {
        let artifacts = AgentConfigurationArtifactStoreConfig::new(
            options
                .agent_configuration_stream
                .clone()
                .ok_or_else(|| anyhow::anyhow!("agent configuration stream is required"))?,
            options
                .agent_configuration_prefix
                .clone()
                .ok_or_else(|| anyhow::anyhow!("agent configuration prefix is required"))?,
            options
                .agent_configuration_minimum_replicas
                .ok_or_else(|| anyhow::anyhow!("agent configuration minimum replicas is required"))?,
        )?;
        host.with_work(
            js.clone(),
            registry.clone(),
            artifacts,
            options.max_bytes,
            options.manage_role_grants,
        )
        .await?
    } else {
        host
    };
    let host = if options.require_role_policy {
        host.with_role_policy(js.clone(), options.max_bytes).await?
    } else {
        host
    };
    let host = if options.team_work_limits {
        host.with_work_limits(js.clone()).await?
    } else {
        host
    };
    let host = if options.team_direct_limits {
        host.with_direct_limits()?
    } else {
        host
    };
    let host = if options.team_handoff_limits {
        host.with_handoff_limits()?
    } else {
        host
    };
    let host = if options.automatic_private_offers {
        host.with_private_offers(js).await?
    } else {
        host
    };
    let host = if options.session_input {
        host.with_session_input(js.clone(), options.max_bytes).await?
    } else {
        host
    };
    let host = if options.session_tool_permissions {
        host.with_tool_permissions(js.clone(), options.max_bytes).await?
    } else {
        host
    };
    Ok(Arc::new(host))
}

#[tokio::main]
async fn main() -> Result<()> {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("check")) {
        return check::run(check::Options::parse_from(std::env::args_os().skip(1))).await;
    }
    let options = Options::parse();
    if options.trace_handoffs {
        // Never enable a general log filter on a host handling private content.
        let stages = tracing_subscriber::filter::filter_fn(|meta| {
            meta.is_event()
                && *meta.level() == tracing::Level::INFO
                && matches!(
                    meta.target(),
                    "trogon_peer_nats::telemetry" | "trogon_team_rpc::handoff"
                )
                && meta.fields().field("trogonai.peer.stage").is_some()
        });
        let output = tracing_subscriber::fmt::layer()
            .with_writer(std::io::stderr)
            .without_time()
            .with_ansi(false)
            .with_level(false)
            .with_target(false)
            .with_filter(stages);
        tracing_subscriber::registry().with(output).try_init()?;
    }
    trogon_std::tls::install_default_crypto_provider();
    ensure!(options.listen.ip().is_loopback(), "Console listener requires loopback");
    ensure!(!options.project.is_empty(), "a Project is required");
    NatsToken::new(&options.tenant)?;
    let registry = AgentRevisionHistoryConfig::new(
        options.agent_stream.clone(),
        options.agent_prefix.clone(),
        options.agent_minimum_replicas,
    )?;
    let auth = DashboardAuthentication::trusted_proxy(
        "teams",
        "trusted-proxy",
        options.issuer.clone(),
        options.audience.clone(),
        options.origin.clone(),
    )?;
    let roots = match SystemEnv.var("TROGONAI_TEAM_OIDC_CA_PEM") {
        Ok(pem) => OidcRoots::from_pem(pem.as_bytes())?,
        Err(std::env::VarError::NotPresent) => OidcRoots::default(),
        Err(std::env::VarError::NotUnicode(_)) => anyhow::bail!("invalid OIDC CA encoding"),
    };
    let proxy = TrustedProxy::discover_trusting(&auth, &options.tenant, &roots).await?;
    let tenant = TenantId {
        value: options.tenant.clone(),
    };
    let project = ProjectId {
        value: options.project.clone(),
    };
    let listener = TcpListener::bind(options.listen).await?;
    let client = authenticated_client().await?;
    let js = jetstream::new(client.clone());
    let peers = if options.managed_peers {
        Some(Box::pin(open_peers(&options, &js, &tenant, &project, &registry)).await?)
    } else {
        None
    };
    let service = open(js, tenant.clone(), project, registry, options.max_bytes).await?;
    let router = console::router(
        service.clone(),
        proxy,
        options.origin,
        tenant.clone(),
        peers.clone(),
        options.manage_team_membership,
    );
    let mut registrations = Vec::new();
    if let Some(host) = &peers {
        registrations.push(("Peer", host.register(&client).await?));
        registrations.push(("channel", host.register_channels(&client).await?));
        if host.work_enabled() {
            registrations.push(("work", host.register_work(&client).await?));
            registrations.push(("job", host.register_jobs(&client).await?));
        }
        if host.session_input_enabled() {
            registrations.push(("session-input", host.register_session_input(&client).await?));
        }
        if host.tool_permissions_enabled() {
            registrations.push((
                "session-tool-permissions",
                host.register_tool_permissions(&client).await?,
            ));
        }
    }
    let registration = serve_team_rpc(&client, tenant, service).await?;
    // A supervisor that requested an ephemeral port needs the bound address
    // after registrations succeed, before it can forward Console requests.
    if options.listen.port() == 0 {
        writeln!(std::io::stdout().lock(), "{}", listener.local_addr()?)?;
    }
    let http = axum::serve(listener, router).with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    });
    // The scheduler is owned by this process. Dropping it leaves the durable obligations for the next host.
    let result = if let Some(host) = peers {
        tokio::select! {
            result = std::future::IntoFuture::into_future(http) => result,
            () = host.run() => return Err(anyhow::anyhow!("peer scheduler stopped")),
        }
    } else {
        http.await
    };
    for (name, service) in registrations.into_iter().rev() {
        service
            .stop()
            .await
            .map_err(|_| anyhow::anyhow!("cannot stop {name} RPC"))?;
    }
    registration
        .stop()
        .await
        .map_err(|_| anyhow::anyhow!("cannot stop Team RPC"))?;
    client.drain().await?;
    Ok(result?)
}

#[cfg(test)]
mod options_tests;
