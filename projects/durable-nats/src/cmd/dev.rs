//! `dev` subcommand: start the durable-nats server in ephemeral dev mode.
//!
//! Uses testcontainers to spin up a NATS 2.14.6 container with JetStream enabled,
//! providing a fresh store without requiring a pre-existing NATS cluster.

use std::time::Duration;

use clap::Args as ClapArgs;
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    runners::AsyncRunner,
    ContainerAsync, GenericImage, ImageExt,
};
use tokio::sync::watch;

/// How long the started container may take to publish its port and accept a client. A healthy start takes about a
/// second; the budget covers a loaded host whose port forwarder has not reached the server yet.
const NATS_READY_TIMEOUT: Duration = Duration::from_secs(15);
const READY_POLL: Duration = Duration::from_millis(50);

#[derive(ClapArgs, Debug)]
#[command(
    about = "Start the durable-nats server in ephemeral dev mode (testcontainers NATS, fresh store)"
)]
pub struct Args {
    /// Total number of partitions
    #[arg(long, default_value_t = 1)]
    pub partitions: usize,

    /// Partition indices to handle (default: all)
    #[arg(long, action = clap::ArgAction::Append)]
    pub subscribe: Vec<usize>,

    /// Enable debug endpoints
    #[arg(long, default_value_t = true)]
    pub debug: bool,

    /// Task retry interval in milliseconds
    #[arg(long, default_value_t = durable_nats::protocol::TASK_RETRY_TTL, value_parser = clap::value_parser!(i64).range(1..=31_536_000_000))]
    pub retry_ttl: i64,

    /// Maximum request deliveries before JetStream emits a repair advisory.
    #[arg(long, value_parser = clap::value_parser!(i64).range(1..))]
    pub max_deliver: Option<i64>,

    /// Maximum time in milliseconds one task acquisition may keep ownership
    /// through heartbeats (default: no limit)
    #[arg(long, value_parser = clap::value_parser!(i64).range(1..=31_536_000_000))]
    pub task_execution_limit: Option<i64>,

    #[command(flatten)]
    pub retention: super::RetentionArgs,
}

pub async fn run(a: Args) -> anyhow::Result<()> {
    a.retention.install()?;
    // The random part keeps names apart when `dev` runs in containers that share a Docker engine and reuse PIDs.
    let container_name = format!(
        "durable-nats-dev-{}-{:08x}",
        std::process::id(),
        rand::random::<u32>()
    );
    #[cfg(unix)]
    let _remover = remove_container_when_process_ends(&container_name)?;

    let container = GenericImage::new("nats", "2.14.6")
        .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
        .with_cmd(["-js"])
        .with_container_name(&container_name)
        .with_mapped_port(0, 4222.tcp())
        // Only this host reaches the broker, which has no authentication. Podman 4.9 reports a port published
        // without an address with an empty one, and testcontainers finds no port in that.
        .with_host_config_modifier(|host| {
            host.publish_all_ports = Some(false);
            for binding in host
                .port_bindings
                .iter_mut()
                .flat_map(|ports| ports.values_mut())
                .flatten()
                .flatten()
            {
                binding.host_ip = Some("127.0.0.1".to_owned());
            }
        })
        .start()
        .await
        .map_err(|e| anyhow::anyhow!("start NATS container: {e}"))?;

    let host_port = published_port(&container, 4222).await?;

    let nats_url = format!("nats://127.0.0.1:{host_port}");
    tracing::info!(nats_url = %nats_url, "NATS container started");

    let nc = connect_when_ready(&nats_url).await?;
    durable_nats::server::validate_broker_version(&nc)?;
    let js = async_nats::jetstream::new(nc.clone());

    durable_nats::stream::ensure_stream(&js, a.partitions).await?;

    let (tx, rx) = watch::channel(true);

    tokio::spawn(async move {
        shutdown_signal().await;
        let _ = tx.send(false);
    });

    let (ready, started) = tokio::sync::oneshot::channel();
    let debug = a.debug;
    tokio::spawn(async move {
        if started.await.is_ok() {
            println!("durable-nats dev server started (testcontainers NATS, fresh store).");
            println!("NATS container: {container_name}");
            if debug {
                println!("Debug endpoints enabled. Press Ctrl+C to stop.");
            } else {
                println!("Press Ctrl+C to stop.");
            }
        }
    });

    let result = durable_nats::server::serve_with_debug_flag_max_deliver_and_limit(
        rx,
        nc.clone(),
        js,
        nats_url,
        a.retry_ttl,
        a.partitions,
        a.subscribe,
        a.debug,
        durable_nats::debug::DebugMode::default(),
        Some(ready),
        a.max_deliver,
        a.task_execution_limit,
    )
    .await;

    nc.flush().await.ok();
    // container is dropped here, which auto-removes it
    drop(container);

    result
}

/// The published host port of a started container, retried while the engine fills in its bindings.
async fn published_port(
    container: &ContainerAsync<GenericImage>,
    port: u16,
) -> anyhow::Result<u16> {
    let deadline = tokio::time::Instant::now() + NATS_READY_TIMEOUT;
    loop {
        match container.get_host_port_ipv4(port).await {
            Ok(port) => return Ok(port),
            Err(error) if tokio::time::Instant::now() >= deadline => {
                return Err(anyhow::anyhow!("get host port: {error}"));
            }
            Err(_) => tokio::time::sleep(READY_POLL).await,
        }
    }
}

/// Connects once the container's published port reaches the NATS server. The server can report ready before the
/// port forwarder accepts connections, so a client that connects right away can be refused.
async fn connect_when_ready(nats_url: &str) -> anyhow::Result<async_nats::Client> {
    let deadline = tokio::time::Instant::now() + NATS_READY_TIMEOUT;
    loop {
        match async_nats::connect(nats_url).await {
            Ok(client) => return Ok(client),
            Err(error) if tokio::time::Instant::now() >= deadline => {
                return Err(anyhow::anyhow!("connect: {error}"));
            }
            Err(_) => tokio::time::sleep(READY_POLL).await,
        }
    }
}

/// Starts a helper that removes the container once this process is gone, for the ends that skip the drop in
/// [`run`]: SIGKILL, an abort, or the SIGHUP of a closed terminal. The kernel closes the returned child's stdin
/// pipe however this process ends, so keep the child until then. The helper has its own process group, so a
/// signal to the terminal's foreground group does not end it first.
#[cfg(unix)]
fn remove_container_when_process_ends(name: &str) -> anyhow::Result<std::process::Child> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    Command::new("sh")
        .args(["-c", r#"cat; exec docker rm --force --volumes "$0""#, name])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| anyhow::anyhow!("start the NATS container remover: {e}"))
}

/// Resolves when SIGINT or SIGTERM is received.
async fn shutdown_signal() {
    use tokio::signal;

    let ctrl_c = async {
        signal::ctrl_c().await.expect("ctrl_c handler");
    };

    #[cfg(unix)]
    {
        use signal::unix::{signal as unix_signal, SignalKind};
        let mut sigterm = unix_signal(SignalKind::terminate()).expect("sigterm handler");
        tokio::select! {
            _ = ctrl_c => {}
            _ = sigterm.recv() => {}
        }
    }

    #[cfg(not(unix))]
    ctrl_c.await;
}
