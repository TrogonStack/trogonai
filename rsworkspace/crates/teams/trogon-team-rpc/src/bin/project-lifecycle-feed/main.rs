//! Production driver for [`trogon_team_nats::ProjectLifecycleFeed`].
//!
//! A dedicated hierarchy-owner process: authenticated TLS operator identity,
//! one tenant, existing protected Project history and checkpoint KV. It never
//! provisions streams or buckets, never prints secrets, and never grants write
//! authority to the Team RPC host. Catch-up runs first, then bounded polling
//! until cancellation. Drift or apply errors fail closed.

mod constants;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Result, bail, ensure};
use clap::Parser;
use serde::Deserialize;
use trogon_nats::{Location, NatsAuth, NatsConfig, NatsTls};
use trogon_std::env::{ReadEnv, SystemEnv};
use trogon_team_nats::{ProjectHistoryConfig, ProjectLifecycleFeed};
use trogonai_proto::teams::TenantId;

use constants::{DEFAULT_POLL_INTERVAL_MS, MAX_POLL_INTERVAL_MS, MIN_POLL_INTERVAL_MS, NATS_CONNECT_TIMEOUT};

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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OperatorNatsWire {
    url: String,
    creds: String,
    ca: Option<String>,
}

#[derive(Debug, thiserror::Error)]
enum OperatorNatsError {
    #[error("could not read the operator NATS file")]
    Read(#[source] std::io::Error),
    #[error("invalid operator NATS file")]
    Parse,
    #[error("project lifecycle feed requires an explicit NATS endpoint")]
    MissingNatsServer,
    #[error("project lifecycle feed requires authenticated TLS operator NATS credentials")]
    Authority,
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
            eprintln!("project-lifecycle-feed failed: {error:#}");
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
    eprintln!(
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
            eprintln!(
                "project-lifecycle-feed applied events_applied={} checkpoint={}",
                outcome.events_applied,
                outcome.checkpoint.as_u64()
            );
        }
    }
}

fn load_operator_nats(path: &Path, env: &impl ReadEnv) -> Result<NatsConfig, OperatorNatsError> {
    let input = std::fs::read_to_string(path).map_err(OperatorNatsError::Read)?;
    let wire: OperatorNatsWire = toml::from_str(&input).map_err(|_| OperatorNatsError::Parse)?;
    operator_nats(&wire.url, &wire.creds, wire.ca.as_deref(), env)
}

/// Builds operator NATS config from the command's own file only.
///
/// Refuses empty servers, credentials that are not a credentials-file path,
/// TLS disabled by ambient `NATS_TLS_DISABLED`, and any unauthenticated
/// connection. Does not read Team host or ambient `NATS_URL` / `NATS_CREDS`
/// as authority.
fn operator_nats<E: ReadEnv>(
    url: &str,
    creds: &str,
    ca: Option<&str>,
    env: &E,
) -> Result<NatsConfig, OperatorNatsError> {
    if url.split(',').any(|server| server.trim().is_empty()) {
        return Err(OperatorNatsError::MissingNatsServer);
    }
    let servers: Vec<_> = url.split(',').map(str::trim).map(str::to_owned).collect();
    if servers
        .iter()
        .any(|server| server.contains(['@', '?', '#']) || !server.starts_with("tls://"))
        || env.var("NATS_TLS_DISABLED").is_ok_and(|value| !value.is_empty())
    {
        return Err(OperatorNatsError::Authority);
    }
    let file = |value: &str| match Location::parse(value) {
        Some(Location::Path(path)) if path.is_absolute() => Ok(Location::Path(path)),
        _ => Err(OperatorNatsError::Authority),
    };
    Ok(NatsConfig {
        servers,
        auth: NatsAuth::Credentials(file(creds)?),
        tls: Ok(NatsTls::Enabled {
            ca: ca.map(file).transpose()?,
            client_cert: None,
        }),
    })
}

fn exact_id(value: &str) -> bool {
    value.len() <= 128
        && !value.is_empty()
        && value.trim() == value
        && !value.contains(['*', '>'])
        && !value.chars().any(char::is_control)
}

fn ensure_resource_name(label: &str, value: &str) -> Result<()> {
    ensure!(
        !value.is_empty() && value.trim() == value && !value.chars().any(char::is_control),
        "{label} must be a non-empty name without leading/trailing whitespace or control characters"
    );
    Ok(())
}

fn ensure_subject_prefix(value: &str) -> Result<()> {
    ensure_resource_name("subject-prefix", value)?;
    if value.contains(['*', '>']) {
        bail!("subject-prefix must be a concrete prefix without NATS wildcards");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
