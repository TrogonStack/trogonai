//! `serve` subcommand: start the durable-nats server against an existing NATS cluster.

use clap::Args as ClapArgs;
use tokio::sync::watch;

#[derive(ClapArgs, Debug)]
#[command(about = "Start the durable-nats server")]
#[group(skip)]
pub struct Args {
    /// NATS server URL
    #[arg(long, default_value = "nats://127.0.0.1:4222")]
    pub nats_url: String,

    /// Total number of partitions
    #[arg(long, default_value_t = 16)]
    pub partitions: usize,

    /// Replicas for both JetStream stores (1..5). Require a match on existing stores.
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=5))]
    pub replicas: Option<u8>,

    /// Concurrent NATS deliveries per partition and engine (1..64).
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=64))]
    pub partition_concurrency: u8,

    /// Partition indices to handle (default: all)
    #[arg(long, action = clap::ArgAction::Append)]
    pub subscribe: Vec<usize>,

    /// Enable debug endpoints (debug.start, debug.stop, debug.reset, debug.tick, debug.snap)
    #[arg(long, default_value_t = false)]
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

impl Args {
    pub fn settings(&self) -> durable_nats::server::ServerSettings {
        durable_nats::server::ServerSettings {
            retry_ttl: self.retry_ttl,
            partitions: self.partitions,
            subscribe_to: self.subscribe.clone(),
            debug: self.debug,
            max_deliver: self.max_deliver,
            task_execution_limit: self.task_execution_limit,
            partition_concurrency: self.partition_concurrency,
        }
    }

    pub async fn bootstrap(
        &self,
        js: &async_nats::jetstream::Context,
    ) -> anyhow::Result<async_nats::jetstream::kv::Store> {
        durable_nats::stream::ensure_stream_with_replicas(js, self.partitions, self.replicas)
            .await?;
        durable_nats::stream::ensure_kv_with_replicas(js, self.replicas).await
    }
}

pub async fn run(a: Args) -> anyhow::Result<()> {
    a.retention.install()?;
    let nc = async_nats::connect(&a.nats_url)
        .await
        .map_err(|e| anyhow::anyhow!("connect: {e}"))?;
    durable_nats::server::validate_broker_version(&nc)?;
    let js = async_nats::jetstream::new(nc.clone());

    let kv = a.bootstrap(&js).await?;

    let (tx, rx) = watch::channel(true);

    tokio::spawn(async move {
        shutdown_signal().await;
        let _ = tx.send(false);
    });

    let (ready, started) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        if started.await.is_ok() {
            println!("Server started. Press Ctrl+C to stop.");
        }
    });

    let result = durable_nats::server::serve_configured(
        rx,
        nc.clone(),
        js,
        kv,
        a.settings(),
        a.nats_url,
        durable_nats::debug::DebugMode::default(),
        Some(ready),
    )
    .await;

    super::shutdown::close_nats(nc, super::shutdown::NATS_CLOSE_GRACE).await;
    result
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
