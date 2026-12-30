//! Single active NATS host for T3 Code's scheduled tasks.

use std::convert::Infallible;

use anyhow::{Context, Result, bail};
use async_nats::{Client, jetstream};
use t3code_tasks::command_host::TaskCommandHost;
use t3code_tasks::constants::{IO_TIMEOUT, LEASE_BUCKET, LEASE_KEY, LEASE_SECONDS, PREFIX, RENEW_SECONDS};
use t3code_tasks::projection::Tasks;
use t3code_tasks::query_host::TaskQueryHost;
use t3code_tasks::store;
use t3code_tasks::timers::Timers;
use trogon_nats::{DottedNatsToken, LeaseRenewInterval, LeaseTtl, NatsConfig, NatsKvLeaseConfig};
use trogon_scheduler::leadership::run_as_leader;
use trogon_std::{env::SystemEnv, fs::SystemFs, signal::shutdown_signal};
use trogon_telemetry::ServiceName;

#[tokio::main]
async fn main() -> Result<()> {
    trogon_telemetry::init_logger(ServiceName::T3CodeTasks, [], &SystemEnv, &SystemFs);
    let result = run().await;
    if let Err(error) = trogon_telemetry::shutdown_otel() {
        tracing::error!(%error, "OpenTelemetry shutdown failed");
    }
    result
}

async fn run() -> Result<()> {
    let config = NatsConfig::from_env(&SystemEnv);
    // On disconnect, let lease renewal fail before a new transport can replay buffered writes.
    let client = trogon_nats::connect_once_with_reconnect_quarantine(
        &config,
        config.auth.clone(),
        IO_TIMEOUT,
        &DottedNatsToken::new("_INBOX")?,
        std::time::Duration::from_secs(LEASE_SECONDS),
    )
    .await
    .map_err(|error| anyhow::anyhow!("{error}"))?;
    let js = jetstream::new(client.clone());
    let lease = NatsKvLeaseConfig::new(
        LEASE_BUCKET,
        LEASE_KEY,
        LeaseTtl::from_secs(LEASE_SECONDS)?,
        LeaseRenewInterval::from_secs(RENEW_SECONDS)?,
    )?;
    let service = async {
        tokio::select! {
            biased;
            () = shutdown_signal() => Ok::<_, Infallible>(Ok(())),
            result = serve(client, &js) => Ok(result),
        }
    };
    run_as_leader(&js, &lease, IO_TIMEOUT, service)
        .await?
        .context("another t3code-tasks service owns this NATS account")?
}

async fn serve(client: Client, js: &jetstream::Context) -> Result<()> {
    let topology = store::provision(js).await.context("provision task storage")?;
    let tasks = Tasks::new(topology.tasks, topology.events.clone());
    tasks.catch_up().await.context("rebuild the task read model")?;
    let timers = Timers::subscribe(client.clone(), &topology.events, topology.store.clone(), tasks.clone()).await?;
    let commands = TaskCommandHost::subscribe(client.clone(), topology.store, tasks.clone()).await?;
    let queries = TaskQueryHost::subscribe(client.clone(), tasks.clone()).await?;
    client.flush().await?;
    tracing::info!(prefix = PREFIX, "task service ready");
    tokio::select! {
        result = Box::pin(commands.serve()) => result.context("command host failed")?,
        result = Box::pin(queries.serve()) => result.context("query host failed")?,
        result = Box::pin(timers.serve()) => result.context("timer processor failed")?,
        never = Box::pin(tasks.keep_caught_up()) => match never {},
    }
    bail!("task service stopped unexpectedly")
}
