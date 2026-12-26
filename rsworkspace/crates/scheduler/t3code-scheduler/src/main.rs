//! Single active NATS host for T3 Code's scheduled task timers.

mod constants;
mod delivery;
mod leadership;
mod read_model;
mod readiness;
mod route;

use clap::Parser;
use std::{path::PathBuf, sync::Arc};

use anyhow::{Context, Result, bail, ensure};
use async_nats::{Client, jetstream};
use trogon_nats::{DottedNatsToken, NatsConfig, connect_once_with_reconnect_quarantine};
use trogon_scheduler::command_host::{RoutedDecider, ScheduleCommandHost, SubjectPrefix};
use trogon_scheduler::processor::execution::ExecutionRuntime;
use trogon_scheduler::query_host::ScheduleQueryHost;
use trogon_std::{
    env::{ReadEnv, SystemEnv},
    fs::SystemFs,
};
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
    let ready_file = readiness::clear_stale(SystemEnv.var_os("TROGON_SCHEDULER_READY_FILE").map(PathBuf::from))?;
    let required = match SystemEnv.var("TROGON_SCHEDULER_REQUIRE_VERIFIED_ROUTE").as_deref() {
        Ok("true") => true,
        Ok("false") | Err(std::env::VarError::NotPresent) => false,
        _ => bail!("TROGON_SCHEDULER_REQUIRE_VERIFIED_ROUTE must be true or false"),
    };
    let read_model = read_model::Selection::from_env(&SystemEnv)?;
    let route = match Options::parse().verified_route {
        Some(file) => Some(route::load(&file).await?),
        None => {
            ensure!(!required, "a verified Scheduler deployment requires --verified-route");
            None
        }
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
    leadership::run(&js, serve(client, &js, route, read_model, ready_file)).await
}

async fn serve(
    client: Client,
    js: &jetstream::Context,
    route: Option<(RoutedDecider, Arc<route::Guard>)>,
    read_model: read_model::Selection,
    ready_file: Option<PathBuf>,
) -> Result<()> {
    let (module, guard) = route.unzip();
    if let Some(guard) = &guard {
        guard.check().await?;
    }
    delivery::provision(js).await?;
    let store = trogon_scheduler::connect_store(client.clone())
        .await
        .context("open scheduler store")?;
    let (read_model, projection) = read_model.open(js, store.schedules_bucket.clone()).await?;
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
    let queries = ScheduleQueryHost::subscribe(client.clone(), prefix, read_model).await?;
    client.flush().await?;
    if let Some(guard) = &guard {
        guard.check().await?;
    }
    let _ready = ready_file.map(readiness::Marker::publish).transpose()?;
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
        never = Box::pin(projection.run(js)) => match never {},
    }
    bail!("scheduler worker stopped unexpectedly")
}
