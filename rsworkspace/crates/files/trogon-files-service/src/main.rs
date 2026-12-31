//! `trogon-files-service` binary: provisions the Files topology and runs the
//! command and query host, the import worker or the sweeper.

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use clap::{Args, Parser, Subcommand};
use tokio_util::sync::CancellationToken;
use trogon_decider_nats::JetStreamStore;
use trogon_decider_nats_server::{CommandEndpoint, PrincipalPrefix, SubjectPrefix, TenantPosition};
use trogon_decider_runtime::SnapshotCadence;
use trogon_files_domain::domain::TenantAccount;
use trogon_files_domain::{FileImportAuthorizer, FilesPrincipals};
use trogon_files_service::client::FilesClient;
use trogon_files_service::constants::FILES_SUBJECT_PREFIX;
#[cfg(feature = "fake-fetcher")]
use trogon_files_service::fetcher::FakeFetcher;
use trogon_files_service::host::FilesHost;
use trogon_files_service::reader::FileImportReader;
use trogon_files_service::redelivery::RedeliveryPolicy;
use trogon_files_service::subjects::FileImportSubjects;
use trogon_files_service::sweeper::Sweeper;
use trogon_files_service::topology::ConsumerDrift;
#[cfg(feature = "fake-fetcher")]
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
    /// Run the import worker. Only builds with the `fake-fetcher` feature can,
    /// until a production fetcher lands.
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
    /// Persist a snapshot after this many events. Zero disables writes and keeps reads enabled.
    #[arg(long, env = "FILES_SNAPSHOT_EVERY_EVENTS", default_value_t = 32)]
    snapshot_every_events: u64,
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
            let endpoint = CommandEndpoint::new(SubjectPrefix::new(FILES_SUBJECT_PREFIX)?, TenantPosition::Absent)?;
            let query_endpoint = FilesHost::query_endpoint_for(&endpoint)?;
            let host = FilesHost::new(
                endpoint,
                query_endpoint,
                store,
                FileImportReader::new(files.events, subjects),
                FileImportAuthorizer::new(principals),
                TenantAccount::new(args.tenant)?,
                SnapshotCadence::every_events(args.snapshot_every_events),
            );
            serve::serve(nats, host, shutdown).await?;
        }
        Command::Worker(args) => run_worker(&nats, &js, &args, policy, shutdown).await?,
        Command::Sweeper(args) => {
            let files = topology::open_files(&js).await?;
            let opened = topology::open_sweeper(&js, &files, &policy, ConsumerDrift::Refuse).await?;
            let sweeper = Arc::new(Sweeper::new(
                client(&nats, &args.principal)?,
                FileImportReader::new(files.events, FileImportSubjects::new()?),
                &opened,
                files.objects,
                policy,
                SystemClock,
            ));
            let stop_advisories = CancellationToken::new();
            let mut advisories = tokio::spawn(
                Arc::clone(&sweeper).run_advisories(opened.advisories, stop_advisories.clone().cancelled_owned()),
            );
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
                joined = &mut advisories => {
                    joined??;
                    anyhow::bail!("the advisory consumer stopped before shutdown");
                }
            }
            stop_advisories.cancel();
            advisories.await??;
        }
    }
    Ok(())
}

#[cfg(feature = "fake-fetcher")]
async fn run_worker(
    nats: &async_nats::Client,
    js: &async_nats::jetstream::Context,
    args: &PrincipalArgs,
    policy: RedeliveryPolicy,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<()> {
    let files = topology::open_files(js).await?;
    let opened = topology::open_worker(js, &files, &policy, ConsumerDrift::Refuse).await?;
    let worker = Arc::new(ImportWorker::new(
        client(nats, args)?,
        FileImportReader::new(files.events, FileImportSubjects::new()?),
        files.objects,
        opened.last_deliveries,
        FakeFetcher::default(),
        policy,
        SystemClock,
    ));
    worker.run(opened.consumer, shutdown).await?;
    Ok(())
}

#[cfg(not(feature = "fake-fetcher"))]
async fn run_worker(
    _nats: &async_nats::Client,
    _js: &async_nats::jetstream::Context,
    _args: &PrincipalArgs,
    _policy: RedeliveryPolicy,
    _shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<()> {
    anyhow::bail!("no production fetcher exists yet; only a build with the `fake-fetcher` feature runs a worker")
}

fn client(nats: &async_nats::Client, args: &PrincipalArgs) -> Result<FilesClient> {
    let prefix = PrincipalPrefix::new(
        &SubjectPrefix::new(FILES_SUBJECT_PREFIX)?,
        PrincipalKind::Service,
        &PrincipalId::new(args.principal_id.clone())?,
    )?;
    Ok(FilesClient::new(nats.clone(), &prefix))
}
