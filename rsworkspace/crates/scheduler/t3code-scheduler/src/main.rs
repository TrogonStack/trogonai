//! Single active NATS host for T3 Code's scheduled task timers.

mod constants;
mod delivery;
mod leadership;
mod route;

use clap::Parser;
use std::{path::PathBuf, sync::Arc};

use anyhow::{Context, Result, bail};
use async_nats::{Client, jetstream};
use trogon_nats::{DottedNatsToken, NatsConfig, connect_once_with_reconnect_quarantine};
use trogon_scheduler::command_host::{RoutedDecider, ScheduleCommandHost, SubjectPrefix};
use trogon_scheduler::processor::execution::ExecutionRuntime;
use trogon_scheduler::query_host::ScheduleQueryHost;
use trogon_std::{env::SystemEnv, fs::SystemFs};
use trogon_telemetry::ServiceName;

use constants::{IO_TIMEOUT, LEASE_SECONDS, PREFIX};

#[derive(Parser)]
struct Options {
    /// Private JSON file pinning an authorized deployment. Reject a missing or changed route.
    #[arg(long)]
    verified_route: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> Result<()> {
    trogon_telemetry::init_logger(ServiceName::T3CodeScheduler, [], &SystemEnv, &SystemFs);
    let result = run().await;
    if let Err(error) = trogon_telemetry::shutdown_otel() {
        tracing::error!(%error, "OpenTelemetry shutdown failed");
    }
    result
}

async fn run() -> Result<()> {
    let route = match Options::parse().verified_route {
        Some(file) => Some(route::load(&file).await?),
        None => None,
    };
    let config = NatsConfig::from_env(&SystemEnv);
    // On disconnect, let lease renewal fail before a new transport can replay buffered writes.
    let client = connect_once_with_reconnect_quarantine(
        &config,
        config.auth.clone(),
        IO_TIMEOUT,
        &DottedNatsToken::new("_INBOX")?,
        std::time::Duration::from_secs(LEASE_SECONDS),
    )
    .await
    .map_err(|error| anyhow::anyhow!("{error}"))?;
    let js = jetstream::new(client.clone());
    leadership::run(&js, serve(client, &js, route)).await
}

async fn serve(
    client: Client,
    js: &jetstream::Context,
    route: Option<(RoutedDecider, Arc<route::Guard>)>,
) -> Result<()> {
    let (module, guard) = route.unzip();
    if let Some(guard) = &guard {
        guard.check().await?;
    }
    delivery::provision(js).await?;
    let store = trogon_scheduler::connect_store(client.clone())
        .await
        .context("open scheduler store")?;
    let execution = ExecutionRuntime::provision(client.clone(), &store)
        .await
        .context("start execution processor")?;
    let prefix = SubjectPrefix::new(PREFIX)?;
    let commands =
        ScheduleCommandHost::subscribe(client.clone(), prefix.clone(), store.event_store, delivery::authorize).await?;
    let commands = match module {
        Some(module) => commands.with_routed_decider(module),
        None => commands,
    };
    let queries = ScheduleQueryHost::subscribe(client.clone(), prefix, store.schedules_bucket).await?;
    client.flush().await?;
    tracing::info!(prefix = PREFIX, "scheduler ready");
    let current = || async {
        match &guard {
            Some(guard) => guard.check().await.is_ok(),
            None => true,
        }
    };
    tokio::select! {
        biased;
        result = route::monitor(guard.clone()) => result.context("lost scheduler route")?,
        result = Box::pin(execution.run_with_authority(current)) => result.context("scheduler execution failed")?,
        result = Box::pin(commands.serve()) => result.context("command host failed")?,
        result = Box::pin(queries.serve()) => result.context("query host failed")?,
    }
    bail!("scheduler worker stopped unexpectedly")
}
