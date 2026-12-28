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
    #[command(flatten)]
    pub engine: super::serve::Args,

    /// Address for the Connect-RPC HTTP listener
    #[arg(long, default_value = "0.0.0.0:8080")]
    pub http_addr: SocketAddr,
}

pub async fn run(args: Args) -> anyhow::Result<()> {
    let a = args.engine;
    a.retention.install()?;
    let nc = async_nats::connect(&a.nats_url)
        .await
        .map_err(|e| anyhow::anyhow!("connect: {e}"))?;
    durable_nats::server::validate_broker_version(&nc)?;
    let js = async_nats::jetstream::new(nc.clone());

    let kv = a.bootstrap(&js).await?;
    let kv_nats = kv.clone();

    let (tx, rx) = watch::channel(true);

    tokio::spawn(async move {
        shutdown_signal().await;
        let _ = tx.send(false);
    });

    let (nats_ready, nats_started) = tokio::sync::oneshot::channel();
    let (http_ready, http_started) = tokio::sync::oneshot::channel();
    let http_addr = args.http_addr;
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
        durable_nats::server::serve_configured(
            rx_nats,
            nc_nats,
            js_nats,
            kv_nats,
            a.settings(),
            nats_url,
            debug_mode,
            Some(nats_ready),
        )
        .await
    };

    let http_task = async {
        durable_nats::connectrpc::serve_connectrpc_with_debug_flag_and_limit(
            args.http_addr,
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
