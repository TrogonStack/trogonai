//! `connect-serve` subcommand: runs both the NATS transport and the
//! Connect-RPC HTTP server concurrently against the same JetStream KV bucket.

use std::net::SocketAddr;

use clap::Args as ClapArgs;
use tokio::sync::watch;

#[derive(ClapArgs, Debug)]
#[command(
    name = "connect-serve",
    about = "Start the durable-nats server with both NATS and Connect-RPC HTTP transports"
)]
pub struct Args {
    /// NATS server URL
    #[arg(long, default_value = "nats://127.0.0.1:4222")]
    pub nats_url: String,

    /// Total number of partitions
    #[arg(long, default_value_t = 16)]
    pub partitions: usize,

    /// Partition indices to handle (default: all)
    #[arg(long, action = clap::ArgAction::Append)]
    pub subscribe: Vec<usize>,

    /// Enable debug endpoints
    #[arg(long, default_value_t = false)]
    pub debug: bool,

    /// Address for the Connect-RPC HTTP listener
    #[arg(long, default_value = "0.0.0.0:8080")]
    pub http_addr: SocketAddr,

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
    let nc = async_nats::connect(&a.nats_url)
        .await
        .map_err(|e| anyhow::anyhow!("connect: {e}"))?;
    durable_nats::server::validate_broker_version(&nc)?;
    let js = async_nats::jetstream::new(nc.clone());

    durable_nats::stream::ensure_stream(&js, a.partitions).await?;
    let kv = durable_nats::stream::ensure_kv(&js).await?;

    let (tx, rx) = watch::channel(true);

    tokio::spawn(async move {
        shutdown_signal().await;
        let _ = tx.send(false);
    });

    let (nats_ready, nats_started) = tokio::sync::oneshot::channel();
    let (http_ready, http_started) = tokio::sync::oneshot::channel();
    let http_addr = a.http_addr;
    tokio::spawn(async move {
        if nats_started.await.is_ok() && http_started.await.is_ok() {
            println!(
                "Server started. NATS transport + Connect-RPC HTTP on {http_addr}. Press Ctrl+C to stop."
            );
        }
    });

    let nc_nats = nc.clone();
    let js_nats = js.clone();
    let nats_url = a.nats_url.clone();
    let rx_nats = rx.clone();
    let rx_http = rx.clone();

    // One debug-mode flag shared by both transports so outbox deferral
    // during debug sessions is consistent across doors.
    let debug_mode = durable_nats::debug::DebugMode::default();
    let debug_mode_http = debug_mode.clone();

    let nats_task = async {
        durable_nats::server::serve_with_debug_flag_max_deliver_and_limit(
            rx_nats,
            nc_nats,
            js_nats,
            nats_url,
            a.retry_ttl,
            a.partitions,
            a.subscribe,
            a.debug,
            debug_mode,
            Some(nats_ready),
            a.max_deliver,
            a.task_execution_limit,
        )
        .await
    };

    let http_task = async {
        durable_nats::connectrpc::serve_connectrpc_with_debug_flag_and_limit(
            a.http_addr,
            nc.clone(),
            js.clone(),
            kv,
            rx_http,
            debug_mode_http,
            a.retry_ttl,
            Some(http_ready),
            a.task_execution_limit,
        )
        .await
    };

    tokio::try_join!(nats_task, http_task)?;

    super::shutdown::close_nats(nc, super::shutdown::NATS_CLOSE_GRACE).await;
    Ok(())
}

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
