//! Explicit hierarchy-owner commands for Agent placement history and projection.
//!
//! Authenticated TLS operator identity, one tenant, existing protected placement
//! history. Mutations append through [`trogon_team_nats::AgentPlacementOwner`]
//! with caller-supplied `expected_revision`, then apply
//! [`trogon_team_nats::AgentPlacementProjection`]. `reconcile` applies the
//! projection alone. `feed` drives [`trogon_team_nats::AgentPlacementFeed`]
//! through one-shot or continuous catch-up with bounded shutdown. Never
//! provisions streams or buckets, never grants Team host write access, and
//! never retries after an ambiguous write.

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
use clap::{Parser, Subcommand, ValueEnum};
use trogon_std::env::SystemEnv;
use trogon_team_nats::{
    AgentPlacementFeed, AgentPlacementOwner, AgentPlacementProjection, PlacementHistoryConfig, PlacementView,
};
use trogon_team_service::TeamServiceError;
use trogonai_proto::teams::{AgentId, ProjectId, TenantId};

use constants::{DEFAULT_POLL_INTERVAL_MS, MAX_POLL_INTERVAL_MS, MIN_POLL_INTERVAL_MS, NATS_CONNECT_TIMEOUT};
use hierarchy_names::{ensure_resource_name, ensure_subject_prefix};
use operator_nats::{exact_id, load_operator_nats};

/// Drive durable Agent placement and `RESOURCE_HIERARCHY` for one tenant.
///
/// Requires an operator NATS identity file and already-provisioned placement
/// history, snapshot, and hierarchy resources. The Team RPC host is not
/// involved and receives no hierarchy write access from this binary.
#[derive(Clone, Debug, Eq, PartialEq, Parser)]
#[command(name = "agent-placement")]
struct Options {
    /// Operator NATS identity file. Required; never inherited from ambient NATS settings.
    #[arg(long)]
    operator_nats_file: PathBuf,
    /// Tenant whose Agent placement this owner commands.
    #[arg(long)]
    tenant: String,
    /// Existing protected Agent placement events stream.
    #[arg(long)]
    events_stream: String,
    /// Existing Agent placement snapshot KV bucket.
    #[arg(long)]
    snapshots_bucket: String,
    /// Placement history subject prefix without trailing wildcards.
    #[arg(long)]
    subject_prefix: String,
    #[command(subcommand)]
    command: Command,
}

/// Catch-up cadence for [`Command::Feed`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
enum Cadence {
    /// Run a single catch-up pass and exit.
    Once,
    /// Keep polling catch-up until cancelled.
    Continuous,
}

#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
enum Command {
    /// Replay placement history for one Agent without mutating hierarchy.
    Get {
        #[arg(long)]
        agent: String,
    },
    /// Place an Agent under a live Project.
    ///
    /// Omit `--expected-revision` only for virgin history. Re-place after
    /// removal supplies the exact positive stream head.
    Place {
        #[arg(long)]
        agent: String,
        #[arg(long)]
        project: String,
        /// Exact positive stream head, or omit for first-ever place.
        #[arg(long)]
        expected_revision: Option<u64>,
    },
    /// Move a placed Agent to another live Project.
    Move {
        #[arg(long)]
        agent: String,
        #[arg(long)]
        source: String,
        #[arg(long)]
        destination: String,
        /// Exact positive placement stream head.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        expected_revision: u64,
    },
    /// Remove current placement.
    Remove {
        #[arg(long)]
        agent: String,
        #[arg(long)]
        source: String,
        /// Exact positive placement stream head.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        expected_revision: u64,
    },
    /// Align `RESOURCE_HIERARCHY` with committed placement history.
    ///
    /// Does not append to owner history.
    Reconcile {
        #[arg(long)]
        agent: String,
    },
    /// Replay this tenant's placement history into `RESOURCE_HIERARCHY`.
    ///
    /// Opens existing protected history and a dedicated checkpoint bucket. Never
    /// provisions streams or buckets. One-shot exits after the first catch-up;
    /// continuous polls until cancellation. Drift or apply errors fail closed.
    Feed {
        /// Existing KV bucket dedicated to this feed's durable checkpoints.
        #[arg(long)]
        checkpoints_bucket: String,
        /// Catch-up cadence after opening the feed.
        #[arg(long, value_enum, default_value_t = Cadence::Continuous)]
        cadence: Cadence,
        /// Milliseconds between catch-up passes when cadence is continuous.
        #[arg(long, default_value_t = DEFAULT_POLL_INTERVAL_MS, value_parser = clap::value_parser!(u64).range(MIN_POLL_INTERVAL_MS..=MAX_POLL_INTERVAL_MS))]
        poll_interval_ms: u64,
    },
}

/// History committed; hierarchy apply failed. Do not retry the mutation.
#[derive(Debug, thiserror::Error)]
#[error(
    "placement history committed revision={revision} but hierarchy projection failed: {source}; run `agent-placement reconcile` for this Agent and do not retry the mutation"
)]
struct ProjectionAfterCommitError {
    revision: u64,
    #[source]
    source: TeamServiceError,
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
        match &self.command {
            Command::Get { agent } | Command::Reconcile { agent } => {
                ensure!(
                    exact_id(agent),
                    "agent must be a non-empty exact id without wildcards or control characters"
                );
            }
            Command::Place {
                agent,
                project,
                expected_revision,
            } => {
                ensure!(
                    exact_id(agent),
                    "agent must be a non-empty exact id without wildcards or control characters"
                );
                ensure!(
                    exact_id(project),
                    "project must be a non-empty exact id without wildcards or control characters"
                );
                if let Some(0) = expected_revision {
                    anyhow::bail!("expected-revision must be a positive stream head when supplied");
                }
            }
            Command::Move {
                agent,
                source,
                destination,
                ..
            } => {
                ensure!(
                    exact_id(agent),
                    "agent must be a non-empty exact id without wildcards or control characters"
                );
                ensure!(
                    exact_id(source),
                    "source must be a non-empty exact id without wildcards or control characters"
                );
                ensure!(
                    exact_id(destination),
                    "destination must be a non-empty exact id without wildcards or control characters"
                );
            }
            Command::Remove { agent, source, .. } => {
                ensure!(
                    exact_id(agent),
                    "agent must be a non-empty exact id without wildcards or control characters"
                );
                ensure!(
                    exact_id(source),
                    "source must be a non-empty exact id without wildcards or control characters"
                );
            }
            Command::Feed {
                checkpoints_bucket,
                poll_interval_ms,
                ..
            } => {
                ensure_resource_name("checkpoints-bucket", checkpoints_bucket)?;
                ensure!(
                    (MIN_POLL_INTERVAL_MS..=MAX_POLL_INTERVAL_MS).contains(poll_interval_ms),
                    "poll-interval-ms must be between {MIN_POLL_INTERVAL_MS} and {MAX_POLL_INTERVAL_MS}"
                );
            }
        }
        Ok(self)
    }

    fn history(&self) -> PlacementHistoryConfig {
        PlacementHistoryConfig {
            events_stream: self.events_stream.clone(),
            snapshots_bucket: self.snapshots_bucket.clone(),
            subject_prefix: self.subject_prefix.clone(),
        }
    }

    fn tenant_id(&self) -> TenantId {
        TenantId {
            value: self.tenant.clone(),
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    match run(Options::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _ = write_failure(io::stderr().lock(), &error);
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
    dispatch(&js, &options).await
}

async fn dispatch(js: &async_nats::jetstream::Context, options: &Options) -> Result<()> {
    match options.command.clone() {
        Command::Get { agent } => {
            let owner = open_owner(js, options).await?;
            let view = owner.get(&AgentId { value: agent }).await.map_err(map_service)?;
            write_view(io::stdout().lock(), &view, None)?;
        }
        Command::Place {
            agent,
            project,
            expected_revision,
        } => {
            let owner = open_owner(js, options).await?;
            let view = owner
                .place(
                    &AgentId { value: agent.clone() },
                    &ProjectId { value: project },
                    expected_revision,
                )
                .await
                .map_err(map_service)?;
            project_after_commit(js, options, &agent, view).await?;
        }
        Command::Move {
            agent,
            source,
            destination,
            expected_revision,
        } => {
            let owner = open_owner(js, options).await?;
            let view = owner
                .move_agent(
                    &AgentId { value: agent.clone() },
                    &ProjectId { value: source },
                    &ProjectId { value: destination },
                    expected_revision,
                )
                .await
                .map_err(map_service)?;
            project_after_commit(js, options, &agent, view).await?;
        }
        Command::Remove {
            agent,
            source,
            expected_revision,
        } => {
            let owner = open_owner(js, options).await?;
            let view = owner
                .remove(
                    &AgentId { value: agent.clone() },
                    &ProjectId { value: source },
                    expected_revision,
                )
                .await
                .map_err(map_service)?;
            project_after_commit(js, options, &agent, view).await?;
        }
        Command::Reconcile { agent } => {
            let projection = open_projection(js, options).await?;
            let agent_id = AgentId { value: agent };
            let view = projection.standing(&agent_id).await.map_err(map_service)?;
            let hierarchy_revision = projection.apply(&agent_id).await.map_err(map_service)?;
            if view != projection.standing(&agent_id).await.map_err(map_service)? {
                return Err(map_service(TeamServiceError::Conflict));
            }
            write_view(io::stdout().lock(), &view, Some(hierarchy_revision))?;
        }
        Command::Feed {
            checkpoints_bucket,
            cadence,
            poll_interval_ms,
        } => {
            let feed = AgentPlacementFeed::open(js, options.tenant_id(), options.history(), &checkpoints_bucket)
                .await
                .map_err(|error| anyhow::anyhow!("could not open agent placement feed: {error}"))?;
            tokio::select! {
                signal = tokio::signal::ctrl_c() => {
                    signal?;
                    let _ = writeln!(io::stderr().lock(), "agent-placement feed stopping after cancellation");
                    Ok::<(), anyhow::Error>(())
                }
                result = drive_feed(feed, cadence, Duration::from_millis(poll_interval_ms)) => result,
            }?;
        }
    }
    Ok(())
}

/// Apply hierarchy after an acknowledged history mutation.
///
/// Projection failure is distinct from append failure: history already
/// committed, so operators must reconcile instead of retrying the mutation.
async fn project_after_commit(
    js: &async_nats::jetstream::Context,
    options: &Options,
    agent: &str,
    view: PlacementView,
) -> Result<()> {
    let result = async {
        let projection = AgentPlacementProjection::open(js, options.tenant_id(), options.history()).await?;
        let id = AgentId {
            value: agent.to_owned(),
        };
        let revision = projection.apply(&id).await?;
        if projection.standing(&id).await? != view {
            return Err(TeamServiceError::Conflict);
        }
        Ok(revision)
    }
    .await;
    match result {
        Ok(hierarchy_revision) => {
            write_view(io::stdout().lock(), &view, Some(hierarchy_revision))?;
            Ok(())
        }
        Err(source) => Err(ProjectionAfterCommitError {
            revision: view.revision.unwrap_or(0),
            source,
        }
        .into()),
    }
}

/// Catch up once, then either exit or poll until cancellation fails closed.
async fn drive_feed(mut feed: AgentPlacementFeed, cadence: Cadence, poll: Duration) -> Result<()> {
    let outcome = feed
        .catch_up()
        .await
        .map_err(|error| anyhow::anyhow!("initial catch-up failed closed: {error}"))?;
    let _ = writeln!(
        io::stderr().lock(),
        "agent-placement feed caught up events_applied={} checkpoint={}",
        outcome.events_applied,
        outcome.checkpoint.as_u64()
    );
    if matches!(cadence, Cadence::Once) {
        return Ok(());
    }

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
                "agent-placement feed applied events_applied={} checkpoint={}",
                outcome.events_applied,
                outcome.checkpoint.as_u64()
            );
        }
    }
}

async fn open_owner(js: &async_nats::jetstream::Context, options: &Options) -> Result<AgentPlacementOwner> {
    AgentPlacementOwner::open(js, options.tenant_id(), options.history())
        .await
        .map_err(|error| anyhow::anyhow!("could not open agent placement owner: {error}"))
}

async fn open_projection(js: &async_nats::jetstream::Context, options: &Options) -> Result<AgentPlacementProjection> {
    AgentPlacementProjection::open(js, options.tenant_id(), options.history())
        .await
        .map_err(|error| anyhow::anyhow!("could not open agent placement projection: {error}"))
}

fn map_service(error: TeamServiceError) -> anyhow::Error {
    match error {
        TeamServiceError::Conflict => anyhow::anyhow!(
            "placement revision changed; re-read with `agent-placement get` and do not retry the previous command"
        ),
        TeamServiceError::Unavailable => anyhow::anyhow!(
            "placement authority unavailable. The outcome may be unknown. Inspect `agent-placement get` and do not retry the mutation"
        ),
        other => anyhow::anyhow!("{other}"),
    }
}

fn write_failure(mut output: impl Write, error: &anyhow::Error) -> io::Result<()> {
    writeln!(output, "agent-placement failed: {error:#}")
}

fn write_view(mut output: impl Write, view: &PlacementView, hierarchy_revision: Option<u64>) -> io::Result<()> {
    let project = view
        .project
        .as_ref()
        .map(|project| project.value.as_str())
        .unwrap_or("");
    let revision = view.revision.map(|revision| revision.to_string()).unwrap_or_default();
    write!(
        output,
        "tenant={} agent={} project={project} revision={revision}",
        view.tenant.value, view.agent.value
    )?;
    if let Some(revision) = hierarchy_revision {
        write!(output, " hierarchy_revision={revision}")?;
    }
    writeln!(output)
}

#[cfg(test)]
mod tests;
