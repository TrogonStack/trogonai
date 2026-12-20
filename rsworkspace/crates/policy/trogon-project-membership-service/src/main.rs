//! `trogon-project-membership-service` binary: provisions the membership
//! topology (including the `PROJECT_MEMBERSHIPS` bucket) and serves the
//! membership commands while projecting them into that bucket.

use std::process::ExitCode;

use anyhow::{Context as _, Result};
use clap::{Parser, Subcommand};
use trogon_decider_nats::JetStreamStore;
use trogon_project_membership_service::projector::MembershipProjector;
use trogon_project_membership_service::service::MembershipService;
use trogon_project_membership_service::subjects::MembershipSubjects;
use trogon_project_membership_service::{host, serve, topology};

#[derive(Debug, Parser)]
#[command(
    name = "trogon-project-membership-service",
    about = "Project membership service (ADR#0117)"
)]
struct Cli {
    #[arg(long, env = "PROJECT_MEMBERSHIP_NATS_URL", default_value = "nats://127.0.0.1:4222")]
    nats_url: String,
    /// NATS credentials file.
    #[arg(long, env = "PROJECT_MEMBERSHIP_NATS_CREDS")]
    nats_creds: Option<std::path::PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Create the event stream and the snapshot, checkpoint and membership buckets.
    Provision,
    /// Answer membership commands and keep the membership bucket current.
    Serve,
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    match run(Cli::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(
                error = format!("{error:#}"),
                "trogon-project-membership-service stopped on an error"
            );
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    let options = match &cli.nats_creds {
        Some(path) => async_nats::ConnectOptions::with_credentials_file(path.clone())
            .await
            .context("failed to read the NATS credentials file")?,
        None => async_nats::ConnectOptions::new(),
    };
    let nats = options
        .connect(&cli.nats_url)
        .await
        .context("failed to connect to NATS")?;
    let js = async_nats::jetstream::new(nats.clone());
    let topology = topology::open(&js).await?;
    match cli.command {
        Command::Provision => tracing::info!("project membership topology provisioned"),
        Command::Serve => {
            let store = JetStreamStore::builder(js, topology.events.clone(), topology.snapshots.clone())
                .with_subject_resolver(MembershipSubjects::new()?);
            let projector = MembershipProjector::new(topology.events, topology.checkpoints, topology.memberships);
            let service = MembershipService::new(store, projector);
            let server = serve::MembershipServer::bind(nats, host::execute_dispatcher(&service)?).await?;
            let stop = tokio_util::sync::CancellationToken::new();
            let projecting = tokio::spawn(serve::keep_projecting(
                service.projector(),
                stop.clone().cancelled_owned(),
            ));
            server
                .run(async {
                    let _ = tokio::signal::ctrl_c().await;
                })
                .await;
            stop.cancel();
            projecting.await?;
        }
    }
    Ok(())
}
