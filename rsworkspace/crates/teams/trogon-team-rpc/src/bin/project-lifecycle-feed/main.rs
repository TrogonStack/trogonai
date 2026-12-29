//! Production driver for [`trogon_team_nats::ProjectLifecycleFeed`].
//!
//! A dedicated hierarchy-owner process: authenticated TLS operator identity,
//! one tenant, existing protected Project history and checkpoint KV. It never
//! provisions streams or buckets, never prints secrets, and never grants write
//! authority to the Team RPC host. Catch-up runs first, then bounded polling
//! until cancellation. Drift or apply errors fail closed.

mod constants;

#[path = "../common/hierarchy_names.rs"]
mod hierarchy_names;
#[path = "../common/operator_nats.rs"]
mod operator_nats;

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Result, ensure};
use clap::Parser;
use trogon_std::env::SystemEnv;
use trogon_team_nats::{ProjectHistoryConfig, ProjectLifecycleFeed};
use trogonai_proto::teams::TenantId;

use constants::{DEFAULT_POLL_INTERVAL_MS, MAX_POLL_INTERVAL_MS, MIN_POLL_INTERVAL_MS, NATS_CONNECT_TIMEOUT};
use hierarchy_names::{ensure_resource_name, ensure_subject_prefix};
use operator_nats::{exact_id, load_operator_nats};

/// Drive Project history into `RESOURCE_HIERARCHY` for one tenant.
///
/// Requires an operator NATS identity file and already-provisioned history,
/// snapshot, hierarchy, and checkpoint resources. The Team RPC host is not
/// involved and receives no hierarchy write access from this binary.
#[derive(Clone, Debug, Eq, PartialEq, Parser)]
#[command(name = "project-lifecycle-feed")]
struct Options {
    /// Operator NATS identity file. Required; never inherited from ambient NATS settings.
    #[arg(long)]
    operator_nats_file: PathBuf,
    /// Tenant whose Project history this owner reconciles.
    #[arg(long)]
    tenant: String,
    /// Existing protected Project events stream.
    #[arg(long)]
    events_stream: String,
    /// Existing Project snapshot KV bucket.
    #[arg(long)]
    snapshots_bucket: String,
    /// Project history subject prefix without trailing wildcards.
    #[arg(long)]
    subject_prefix: String,
    /// Existing KV bucket dedicated to this feed's durable checkpoints.
    #[arg(long)]
    checkpoints_bucket: String,
    /// Milliseconds between catch-up passes after the first catch-up.
    #[arg(long, default_value_t = DEFAULT_POLL_INTERVAL_MS, value_parser = clap::value_parser!(u64).range(MIN_POLL_INTERVAL_MS..=MAX_POLL_INTERVAL_MS))]
    poll_interval_ms: u64,
}

impl Options {
    fn validated(self) -> Result<Self> {
        ensure!(
            exact_id(&self.tenant),
            "tenant must be a non-empty exact id without wildcards or control characters"
        );
        ensure_resource_name("events-stream", &self.events_stream)?;
        ensure_resource_name("snapshots-bucket", &self.snapshots_bucket)?;
        ensure_subject_prefix(&self.subject_prefix)?;
        ensure_resource_name("checkpoints-bucket", &self.checkpoints_bucket)?;
        ensure!(
            (MIN_POLL_INTERVAL_MS..=MAX_POLL_INTERVAL_MS).contains(&self.poll_interval_ms),
            "poll-interval-ms must be between {MIN_POLL_INTERVAL_MS} and {MAX_POLL_INTERVAL_MS}"
        );
        Ok(self)
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Options::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "project-lifecycle-feed failed: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(options: Options) -> Result<()> {
    let options = options.validated()?;
    let config = load_operator_nats(&options.operator_nats_file, &SystemEnv)?;
    let client = trogon_nats::connect(&config, NATS_CONNECT_TIMEOUT)
        .await
        .map_err(|_| anyhow::anyhow!("could not connect to the operator NATS endpoint"))?;
    let js = async_nats::jetstream::new(client);
    let feed = ProjectLifecycleFeed::open(
        &js,
        TenantId {
            value: options.tenant.clone(),
        },
        ProjectHistoryConfig {
            events_stream: options.events_stream.clone(),
            snapshots_bucket: options.snapshots_bucket.clone(),
            subject_prefix: options.subject_prefix.clone(),
        },
        &options.checkpoints_bucket,
    )
    .await
    .map_err(|error| anyhow::anyhow!("could not open project lifecycle feed: {error}"))?;

    tokio::select! {
        signal = tokio::signal::ctrl_c() => Ok(signal?),
        result = drive(feed, Duration::from_millis(options.poll_interval_ms)) => result,
    }
}

async fn drive(mut feed: ProjectLifecycleFeed, poll: Duration) -> Result<()> {
    let outcome = feed
        .catch_up()
        .await
        .map_err(|error| anyhow::anyhow!("initial catch-up failed closed: {error}"))?;
    let _ = writeln!(
        io::stderr().lock(),
        "project-lifecycle-feed caught up events_applied={} checkpoint={}",
        outcome.events_applied,
        outcome.checkpoint.as_u64()
    );

    let mut tick = tokio::time::interval(poll);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first tick completes immediately; the initial catch-up already ran.
    tick.tick().await;

    loop {
        tick.tick().await;
        let outcome = feed
            .catch_up()
            .await
            .map_err(|error| anyhow::anyhow!("catch-up failed closed: {error}"))?;
        if outcome.events_applied > 0 {
            let _ = writeln!(
                io::stderr().lock(),
                "project-lifecycle-feed applied events_applied={} checkpoint={}",
                outcome.events_applied,
                outcome.checkpoint.as_u64()
            );
        }
    }
}

#[cfg(test)]
mod tests;
