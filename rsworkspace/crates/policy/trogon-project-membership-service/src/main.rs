//! `trogon-project-membership-service` binary: provisions the membership
//! topology (including the `PROJECT_MEMBERSHIPS` bucket) and serves the
//! membership commands while projecting them into that bucket.

use std::process::ExitCode;

use anyhow::{Context as _, Result};
use clap::{Parser, Subcommand};
use trogon_decider_nats::JetStreamStore;
use trogon_project_membership_service::client::{self, GrantedRole, Operation};
use trogon_project_membership_service::project_creation::ProjectCreationProjector;
use trogon_project_membership_service::projector::MembershipProjector;
use trogon_project_membership_service::service::MembershipService;
use trogon_project_membership_service::subjects::MembershipSubjects;
use trogon_project_membership_service::{host, serve, topology};

#[derive(Debug, Parser)]
#[command(
    name = "trogon-project-membership-service",
    about = "Project membership service (ADR#0120)"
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
    /// Establish creators from a protected, host-only project event stream.
    FollowProjects {
        /// Only consume this tenant's records. Use a separate membership account per tenant.
        #[arg(long)]
        tenant: String,
        #[arg(long)]
        events_stream: String,
        /// Project history root, without a trailing dot or wildcard.
        #[arg(long)]
        subject_prefix: String,
        #[arg(long, env = "PROJECT_MEMBERSHIP_SERVICE_PRINCIPAL")]
        service_principal: String,
    },
    /// Name a project's first administrator, as the service principal.
    ///
    /// The command is sent under the subject `project_membership.service.{id}...`
    /// and the server only trusts that subject when NATS permissions let this
    /// connection's credentials publish there, so `--nats-creds` must be an
    /// operator credential allowed to publish as the service principal.
    Establish {
        #[arg(long)]
        project: String,
        #[arg(long)]
        administrator: String,
        /// The service principal id the credentials may publish as.
        #[arg(long, env = "PROJECT_MEMBERSHIP_SERVICE_PRINCIPAL")]
        service_principal: String,
    },
    /// Grant a project role, as an acting administrator.
    Grant {
        #[arg(long)]
        project: String,
        #[arg(long)]
        principal: String,
        #[arg(long, value_enum)]
        role: GrantedRole,
        /// The administrator the credentials may publish as.
        #[arg(long)]
        acting_administrator: String,
    },
    /// Revoke a project role, as an acting administrator.
    Revoke {
        #[arg(long)]
        project: String,
        #[arg(long)]
        principal: String,
        #[arg(long)]
        acting_administrator: String,
    },
}

impl Command {
    /// The client operation this subcommand sends, if it is one.
    fn operation(&self) -> Option<Operation> {
        match self {
            Self::Establish {
                project,
                administrator,
                service_principal,
            } => Some(Operation::Establish {
                project: project.clone(),
                administrator: administrator.clone(),
                service_principal: service_principal.clone(),
            }),
            Self::Grant {
                project,
                principal,
                role,
                acting_administrator,
            } => Some(Operation::Grant {
                project: project.clone(),
                principal: principal.clone(),
                role: *role,
                acting_administrator: acting_administrator.clone(),
            }),
            Self::Revoke {
                project,
                principal,
                acting_administrator,
            } => Some(Operation::Revoke {
                project: project.clone(),
                principal: principal.clone(),
                acting_administrator: acting_administrator.clone(),
            }),
            Self::Provision | Self::Serve | Self::FollowProjects { .. } => None,
        }
    }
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

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(debug_remnants, reason = "the operation result is the CLI command's output")
)]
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
    let operation = cli.command.operation();
    if let Some(operation) = operation {
        let outcome = client::send(&nats, operation).await?;
        println!("{outcome}");
        return if outcome.is_success() {
            Ok(())
        } else {
            anyhow::bail!("the command was not applied")
        };
    }
    let js = async_nats::jetstream::new(nats.clone());
    match cli.command {
        Command::Establish { .. } | Command::Grant { .. } | Command::Revoke { .. } => {}
        Command::Provision => {
            topology::open(&js).await?;
            tracing::info!("project membership topology provisioned");
        }
        Command::FollowProjects {
            tenant,
            events_stream,
            subject_prefix,
            service_principal,
        } => {
            let mut projector =
                ProjectCreationProjector::open(nats, &tenant, &events_stream, &subject_prefix, &service_principal)
                    .await?;
            let mut tick = tokio::time::interval(trogon_project_membership_service::constants::PROJECTOR_TICK);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    signal = tokio::signal::ctrl_c() => { signal?; break; }
                    _ = tick.tick() => {
                        if let Err(error) = projector.catch_up().await {
                            tracing::warn!(%error, "project creation replay failed, retrying from checkpoint");
                        }
                    }
                }
            }
        }
        Command::Serve => {
            let topology = topology::open(&js).await?;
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
