#[cfg(feature = "scheduler-target")]
mod dashboard;

use anyhow::{Context as _, Result, ensure};
use clap::{Parser, Subcommand};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    path::PathBuf,
    time::Duration,
};
use trogon_nats::NatsConfig;
use trogon_std::env::SystemEnv;
use trogon_verification::{
    Principal, Service,
    delivery::Delivery,
    edge,
    jetstream::JetStreamJournal,
    lifecycle::LifecycleView,
    now,
    proof::ProofView,
    report, valid_token,
    wire::{Command, Receipt},
};

#[derive(Parser)]
#[command(about = "Operate a verification project in one isolated NATS account")]
struct Options {
    #[arg(long)]
    project: String,
    #[arg(long, default_value_t = 1)]
    replicas: usize,
    #[arg(long)]
    incarnation: Option<String>,
    #[command(subcommand)]
    operation: Operation,
}

#[derive(Subcommand)]
enum Operation {
    /// Provision a new journal, evidence bucket and isolated guard probe.
    Init,
    /// Read the project from the retained journal without executing work.
    Inspect,
    /// Stage a private immutable object and verify its readback.
    Stage { file: PathBuf },
    /// Bind a grant subject protected by the account ACL to one principal.
    Serve { grant: String, actor: String, role: String },
    /// Send a diagnostic JSON command over its authorized NATS subject.
    Submit { grant: String, file: PathBuf },
    #[cfg(feature = "scheduler-target")]
    /// Verify detached approvals from a single independently authorized grant.
    ServeReview {
        grant: String,
        actor: String,
        role: String,
        public_key: PathBuf,
    },
    #[cfg(feature = "scheduler-target")]
    /// Send a reviewed command and its detached SSH signature on the reviewer's grant.
    SubmitReview {
        grant: String,
        document: PathBuf,
        signature: PathBuf,
    },
    /// Run a bounded live scan for outstanding proof work.
    Process {
        #[arg(long, default_value_t = 32)]
        limit: usize,
    },
    /// Reconcile an authorized report execution through a Sandbox provider.
    ReportLive { file: PathBuf },
    /// Exercise isolated, synthetic report execution in a test account.
    ReportFixture {
        #[arg(value_parser=["kubernetes","wasmcloud"])]
        provider: String,
        schedule: String,
        sequence: u64,
    },
    #[cfg(feature = "scheduler-target")]
    /// Check the merged checkout and write an unsigned request for the route publisher.
    PrepareRoute(trogon_verification::workflow::route::Prepare),
    #[cfg(feature = "scheduler-target")]
    /// Serve only the approved Scheduler component on a local pod interface.
    ServeRoute(trogon_verification::workflow::route::Serve),
    #[cfg(feature = "scheduler-target")]
    /// Record Git checkout evidence and return the next independent review request.
    Repository(trogon_verification::workflow::repository::Options),
    #[cfg(feature = "scheduler-target")]
    /// Advance the Scheduler release to the next review.
    Workflow(trogon_verification::workflow::Options),
    #[cfg(feature = "scheduler-target")]
    /// Serve the project dashboard on the loopback interface.
    Dashboard(dashboard::Options),
    #[cfg(feature = "scheduler-target")]
    /// Deliver or reconcile a recorded Scheduler target operation.
    Target {
        root: PathBuf,
        operation: String,
        #[arg(long)]
        component: Option<PathBuf>,
    },
}

#[derive(Serialize)]
struct JournalIdentity {
    incarnation: String,
}

#[derive(Serialize)]
struct Inspection<'a> {
    project: &'a str,
    head: u64,
    position: u64,
    policy: &'a str,
    withdrawn: &'a BTreeSet<String>,
    proof: ProofView<'a>,
    lifecycle: Vec<LifecycleView<'a>>,
    deliveries: &'a BTreeMap<String, Delivery>,
    receipts: &'a [Receipt],
}

fn inspect<'a>(project: &'a str, state: &'a trogon_verification::Project) -> Result<Inspection<'a>> {
    Ok(Inspection {
        project,
        head: state.head,
        position: state.position,
        policy: &state.policy,
        withdrawn: &state.withdrawn,
        proof: state.proofs.view(now()?, &state.restrictions(), &state.policy),
        lifecycle: state.lifecycle.view(),
        deliveries: &state.deliveries,
        receipts: &state.receipts,
    })
}

fn print(value: impl Serialize) -> Result<()> {
    let mut output = io::stdout().lock();
    serde_json::to_writer_pretty(&mut output, &value)?;
    writeln!(output)?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = Options::parse();
    let project = &options.project;
    ensure!(valid_token(project), "invalid project");
    let config = NatsConfig::from_env(&SystemEnv);
    #[cfg(feature = "scheduler-target")]
    if matches!(options.operation, Operation::PrepareRoute(_) | Operation::ServeRoute(_)) {
        let local_test = cfg!(debug_assertions)
            && options.replicas == 1
            && project == "signed-test"
            && config.servers.len() == 1
            && config.servers[0]
                .strip_prefix("nats://127.0.0.1:")
                .is_some_and(|port| port.parse::<u16>().is_ok());
        ensure!(
            local_test
                || (options.replicas == 3
                    && project != "signed-test"
                    && matches!(config.tls, Ok(trogon_nats::tls::NatsTls::Enabled { .. }))
                    && matches!(config.auth, trogon_nats::auth::NatsAuth::Credentials(_))),
            "routes require a replicated, authenticated TLS account"
        );
    }
    let client = trogon_nats::connect(&config, Duration::from_secs(10)).await?;
    match &options.operation {
        Operation::Init => {
            let journal = JetStreamJournal::open(client, options.replicas).await?;
            return print(JournalIdentity {
                incarnation: journal.incarnation(),
            });
        }
        Operation::Submit { grant, file } => {
            let command: Command = serde_json::from_slice(&fs::read(file)?)?;
            ensure!(&command.project == project, "project mismatch");
            let receipt = edge::request(&client, grant, &command).await?;
            print(&receipt)?;
            ensure!(receipt.refusal.is_empty(), "command refused");
            return Ok(());
        }
        #[cfg(feature = "scheduler-target")]
        Operation::SubmitReview {
            grant,
            document,
            signature,
        } => {
            let receipt = trogon_verification::review::submit(&client, project, grant, document, signature).await?;
            print(&receipt)?;
            ensure!(receipt.refusal.is_empty(), "review refused");
            return Ok(());
        }
        Operation::ReportLive { file } => {
            let request: report::LiveRequest = serde_json::from_slice(&fs::read(file)?)?;
            return print(report::run_live(client, project, &request).await?);
        }
        Operation::ReportFixture {
            provider,
            schedule,
            sequence,
        } => {
            let adapter = if provider == "kubernetes" {
                report::Provider::Kubernetes
            } else {
                report::Provider::WasmCloud
            };
            return print(report::run_fixture(client, project, adapter, schedule, *sequence).await?);
        }
        _ => {}
    }
    let pinned = options
        .incarnation
        .as_deref()
        .context("pin --incarnation to the value returned by init")?;
    let store = JetStreamJournal::resume(client.clone(), options.replicas, pinned).await?;
    let service = Service::new(store.clone());
    match options.operation {
        Operation::Stage { file } => {
            ensure!(fs::metadata(&file)?.len() <= 64 << 20, "oversized evidence");
            print(store.stage(project, &fs::read(file)?).await?)
        }
        Operation::Serve { grant, actor, role } => {
            edge::serve(
                &client,
                &service,
                Principal {
                    actor: &actor,
                    role: &role,
                    project,
                },
                &grant,
            )
            .await
        }
        #[cfg(feature = "scheduler-target")]
        Operation::ServeReview {
            grant,
            actor,
            role,
            public_key,
        } => {
            trogon_verification::review::serve(
                &client,
                &store,
                Principal {
                    project,
                    actor: &actor,
                    role: &role,
                },
                &grant,
                &public_key,
            )
            .await
        }
        Operation::Process { limit } => print(service.process(project, limit).await?),
        Operation::Inspect => {
            let state = service.load(project).await?;
            print(inspect(project, &state)?)
        }
        #[cfg(feature = "scheduler-target")]
        Operation::PrepareRoute(args) => trogon_verification::workflow::route::prepare(&store, project, args).await,
        #[cfg(feature = "scheduler-target")]
        Operation::ServeRoute(args) => trogon_verification::workflow::route::serve(store, project, args).await,
        #[cfg(feature = "scheduler-target")]
        Operation::Repository(args) => {
            print(trogon_verification::workflow::repository::run(&store, project, &args).await?)
        }
        #[cfg(feature = "scheduler-target")]
        Operation::Workflow(args) => print(trogon_verification::workflow::run(&store, project, &args).await?),
        #[cfg(feature = "scheduler-target")]
        Operation::Dashboard(args) => dashboard::serve(client, store, project, options.replicas, args).await,
        #[cfg(feature = "scheduler-target")]
        Operation::Target {
            root,
            operation,
            component,
        } => print(
            trogon_verification::target_worker::deliver(&store, project, &root, &operation, component.as_deref())
                .await?,
        ),
        _ => anyhow::bail!("unsupported operation"),
    }
}
