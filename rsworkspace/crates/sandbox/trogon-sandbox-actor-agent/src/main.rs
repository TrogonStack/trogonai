#[path = "main/boot_diagnostic/mod.rs"]
mod boot_diagnostic;

#[path = "main/constants.rs"]
mod constants;
#[path = "main/find_control_disk/mod.rs"]
mod find_control_disk;

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use constants::DEFAULT_AGENT_PORT;
use tokio_util::sync::CancellationToken;
use tracing::info;
use trogon_sandbox_actor_agent::{
    ACTOR_ID_PATH, ActorIdentitySource, AgentState, MIN_SUPPORTED_WORKER_PROTOCOL_VERSION,
    MIN_WORKER_PROTOCOL_VERSION_ENV, router, serve, serve_vsock, try_min_protocol_version_from_env,
};
use trogon_sandbox_actor_agent::{control_router, control_tls_config, serve_control_tls};
use trogon_std::env::SystemEnv;

#[derive(Debug, Parser)]
#[command(
    name = "trogon-sandbox-actor-agent",
    about = "In-actor HTTP agent for the sandbox provider"
)]
struct Args {
    #[arg(long, env = "SANDBOX_ACTOR_AGENT_PORT", default_value_t = DEFAULT_AGENT_PORT)]
    port: u16,

    #[arg(long, env = "SANDBOX_ACTOR_AGENT_BIND", default_value = "0.0.0.0")]
    bind: IpAddr,

    #[arg(long, env = "SANDBOX_ACTOR_AGENT_ACTOR_ID_PATH", default_value = ACTOR_ID_PATH)]
    actor_id_path: PathBuf,

    #[arg(long, env = "SANDBOX_ACTOR_AGENT_CONTROL_TLS_DIR", conflicts_with_all = ["control_disk", "discover_control_disk", "vsock_port", "reverse_control"])]
    control_tls_dir: Option<PathBuf>,

    /// Serve authenticated control on guest-initiated connections to the isolated host.
    #[arg(long, env = "SANDBOX_ACTOR_AGENT_REVERSE_CONTROL", requires = "bootstrap_address", conflicts_with_all = ["control_disk", "control_tls_dir", "discover_control_disk", "vsock_port"])]
    reverse_control: Option<SocketAddr>,

    /// Fetch one boot identity before accepting work.
    #[arg(long, env = "SANDBOX_ACTOR_AGENT_BOOTSTRAP_ADDRESS", requires = "reverse_control")]
    bootstrap_address: Option<SocketAddr>,
    #[arg(long, env = "SANDBOX_ACTOR_AGENT_CONTROL_DISK", conflicts_with_all = ["control_tls_dir", "discover_control_disk", "vsock_port", "reverse_control"])]
    control_disk: Option<PathBuf>,
    #[arg(long, env = "SANDBOX_ACTOR_AGENT_DISCOVER_CONTROL_DISK", conflicts_with_all = ["control_tls_dir", "control_disk", "vsock_port", "reverse_control"])]
    discover_control_disk: bool,

    /// Listen on AF_VSOCK (any CID) instead of TCP.
    #[arg(long, env = "SANDBOX_ACTOR_AGENT_VSOCK_PORT")]
    vsock_port: Option<u32>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let diagnostic = boot_diagnostic::BootDiagnostic::from_env(&SystemEnv);
    diagnostic.emit(boot_diagnostic::Phase::AsyncEntry, &mut std::io::stderr().lock());
    let args = Args::parse();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let minimum = try_min_protocol_version_from_env(
        &SystemEnv,
        MIN_WORKER_PROTOCOL_VERSION_ENV,
        MIN_SUPPORTED_WORKER_PROTOCOL_VERSION,
    )?;
    let state = Arc::new(
        AgentState::new(ActorIdentitySource::new(args.actor_id_path))
            .with_min_worker_protocol_version(minimum)
            .with_reserved_ports(
                [
                    Some(args.port),
                    args.reverse_control.map(|value| value.port()),
                    args.bootstrap_address.map(|value| value.port()),
                ]
                .into_iter()
                .flatten(),
            ),
    );
    let cancel = CancellationToken::new();
    let shutdown = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            shutdown.cancel();
        }
    });

    if let (Some(address), Some(bootstrap)) = (args.reverse_control, args.bootstrap_address) {
        diagnostic.emit(boot_diagnostic::Phase::BootstrapEnter, &mut std::io::stderr().lock());
        let tls = trogon_sandbox_actor_agent::bootstrap_tls(bootstrap).await?;
        trogon_sandbox_actor_agent::serve_reverse_control(address, control_router(state), tls, cancel).await;
        return Ok(());
    }
    let disk = if args.discover_control_disk {
        Some(find_control_disk::find_control_disk()?)
    } else {
        args.control_disk.map(std::fs::File::open).transpose()?
    };
    let tls = match (disk, args.control_tls_dir) {
        (Some(source), _) => Some(trogon_sandbox_actor_agent::control_disk_tls(source)?),
        (_, Some(directory)) => Some(control_tls_config(&directory)?),
        _ => None,
    };
    if let Some(tls) = tls {
        let listener = tokio::net::TcpListener::bind(SocketAddr::new(args.bind, args.port)).await?;
        info!(addr = %listener.local_addr()?, "actor agent listening for authenticated worker");
        return Ok(serve_control_tls(listener, control_router(state), tls, cancel).await?);
    }
    let app = router(state);
    match args.vsock_port {
        Some(port) => serve_vsock(port, app, cancel).await?,
        None => {
            let addr = SocketAddr::new(args.bind, args.port);
            let listener = tokio::net::TcpListener::bind(addr).await?;
            info!(%addr, "actor agent listening");
            serve(listener, app, cancel).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "main/reverse_cli_tests.rs"]
mod reverse_cli_tests;
