//! `trogon-files-service` binary: provisions the Files topology and runs the
//! command and query host, the import worker or the sweeper.

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use clap::{Args, Parser, Subcommand};
use trogon_decider_nats::JetStreamStore;
use trogon_decider_nats_server::{CommandEndpoint, PrincipalPrefix, SubjectPrefix, TenantPosition};
use trogon_files_domain::domain::TenantAccount;
use trogon_files_domain::{FileImportAuthorizer, FilesPrincipals};
use trogon_files_service::client::FilesClient;
use trogon_files_service::constants::FILES_SUBJECT_PREFIX;
use trogon_files_service::fetcher::FakeFetcher;
use trogon_files_service::host::FilesHost;
use trogon_files_service::reader::FileImportReader;
use trogon_files_service::redelivery::RedeliveryPolicy;
use trogon_files_service::subjects::FileImportSubjects;
use trogon_files_service::sweeper::Sweeper;
use trogon_files_service::worker::ImportWorker;
use trogon_files_service::{serve, topology};
use trogon_identity_types::{PrincipalId, PrincipalKind};
use trogon_std::time::SystemClock;

#[derive(Debug, Parser)]
#[command(name = "trogon-files-service", about = "Files import service (ADR#0108)")]
struct Cli {
    #[arg(long, env = "FILES_NATS_URL", default_value = "nats://127.0.0.1:4222")]
    nats_url: String,
    /// NATS credentials file.
    #[arg(long, env = "FILES_NATS_CREDS")]
    nats_creds: Option<std::path::PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Create the streams, buckets and consumers the service runs on.
    Provision,
    /// Answer Files commands and the GetFileImport query.
    Serve(ServeArgs),
    /// Run the import worker. Only the fake fetcher exists so far.
    Worker(PrincipalArgs),
    /// Run the sweeper.
    Sweeper(SweeperArgs),
}

#[derive(Debug, Args)]
struct ServeArgs {
    #[arg(long, env = "FILES_TENANT")]
    tenant: String,
    #[arg(long, env = "FILES_BOARD_PRINCIPAL")]
    board_principal: String,
    #[arg(long, env = "FILES_WORKER_PRINCIPAL")]
    worker_principal: String,
    #[arg(long, env = "FILES_SWEEPER_PRINCIPAL")]
    sweeper_principal: String,
}

#[derive(Debug, Args)]
struct PrincipalArgs {
    /// The service principal id this process sends commands as.
    #[arg(long, env = "FILES_PRINCIPAL_ID")]
    principal_id: String,
}

#[derive(Debug, Args)]
struct SweeperArgs {
    #[command(flatten)]
    principal: PrincipalArgs,
    /// Seconds between sweeper passes.
    #[arg(long, env = "FILES_SWEEP_INTERVAL_SECS", default_value_t = 30)]
    interval_secs: u64,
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
            tracing::error!(error = format!("{error:#}"), "trogon-files-service stopped on an error");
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
    let policy = RedeliveryPolicy::v1()?;
    let shutdown = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    match cli.command {
        Command::Provision => {
            topology::provision(&js, &policy).await?;
            tracing::info!("files topology provisioned");
        }
        Command::Serve(args) => {
            let files = topology::open_files(&js).await?;
            let subjects = FileImportSubjects::new()?;
            let store = JetStreamStore::builder(js.clone(), files.events.clone(), files.snapshots.clone())
                .with_subject_resolver(subjects.clone());
            let principals = FilesPrincipals {
                board: PrincipalId::new(args.board_principal)?,
                worker: PrincipalId::new(args.worker_principal)?,
                sweeper: PrincipalId::new(args.sweeper_principal)?,
            };
            let host = FilesHost::new(
                CommandEndpoint::new(SubjectPrefix::new(FILES_SUBJECT_PREFIX)?, TenantPosition::Absent)?,
                store,
                FileImportReader::new(files.events, subjects),
                FileImportAuthorizer::new(principals),
                TenantAccount::new(args.tenant)?,
            );
            serve::serve(nats, host, shutdown).await?;
        }
        Command::Worker(args) => {
            let files = topology::open_files(&js).await?;
            let consumer = topology::open_worker_consumer(&files, &policy).await?;
            let worker = Arc::new(ImportWorker::new(
                client(&nats, &args)?,
                FileImportReader::new(files.events, FileImportSubjects::new()?),
                files.objects,
                FakeFetcher::default(),
                policy,
                SystemClock,
            ));
            worker.run(consumer, shutdown).await?;
        }
        Command::Sweeper(args) => {
            let files = topology::open_files(&js).await?;
            let opened = topology::open_sweeper(&js, &files, &policy).await?;
            let sweeper = Arc::new(Sweeper::new(
                client(&nats, &args.principal)?,
                FileImportReader::new(files.events, FileImportSubjects::new()?),
                opened.worker,
                opened.sweep,
                opened.unstarted,
                files.objects,
                policy,
                SystemClock,
            ));
            let advisories = tokio::spawn(Arc::clone(&sweeper).run_advisories(opened.advisories, async {
                let _ = tokio::signal::ctrl_c().await;
            }));
            let passes = async {
                let mut interval = tokio::time::interval(Duration::from_secs(args.interval_secs.max(1)));
                loop {
                    interval.tick().await;
                    match sweeper.tick().await {
                        Ok(report) => tracing::info!(?report, "sweeper pass finished"),
                        Err(error) => tracing::warn!(%error, "sweeper pass failed"),
                    }
                }
            };
            tokio::select! {
                () = passes => {}
                () = shutdown => {}
            }
            advisories.await??;
        }
    }
    Ok(())
}

fn client(nats: &async_nats::Client, args: &PrincipalArgs) -> Result<FilesClient> {
    let prefix = PrincipalPrefix::new(
        &SubjectPrefix::new(FILES_SUBJECT_PREFIX)?,
        PrincipalKind::Service,
        &PrincipalId::new(args.principal_id.clone())?,
    )?;
    Ok(FilesClient::new(nats.clone(), &prefix))
}
