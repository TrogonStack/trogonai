mod host;
mod patch;

use std::path::PathBuf;
use std::time::Duration;
use std::{fs, io::Read};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use host::Host;
use serde_json::Value;
use trogon_nats::{NatsConfig, connect};
use trogon_std::env::SystemEnv;
use trogon_workflows::activation::Event;
use trogon_workflows::journal::{Journal, QueueDecision, Start};
use trogon_workflows::{recipe, stream};

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    action: Action,
}

#[derive(clap::Args)]
struct Execution {
    recipe: PathBuf,
    #[arg(long)]
    checkout: Option<PathBuf>,
    #[arg(long)]
    agents: PathBuf,
    #[arg(long)]
    journal: PathBuf,
}

#[derive(Subcommand)]
enum Action {
    /// Check a local JSON or YAML recipe and all its includes without invoking agents.
    Validate { recipe: PathBuf },
    /// Run with a stable request ID. Repeating the same request resumes it.
    Run {
        #[command(flatten)]
        execution: Execution,
        #[arg(long)]
        id: String,
        #[arg(long, default_value = "{}")]
        inputs: String,
    },
    /// Process one verified event envelope from stdin.
    Event {
        #[command(flatten)]
        execution: Execution,
        #[arg(long, requires = "delivery")]
        approve_head: Option<String>,
        #[arg(long, requires = "approve_head")]
        delivery: Option<String>,
    },
    /// List queued fork reviews that still need a decision or reconciliation.
    Approvals {
        #[arg(long)]
        journal: PathBuf,
    },
    /// Execute one queued fork delivery after checking its immutable revision.
    Approve {
        #[command(flatten)]
        execution: Execution,
        #[arg(long)]
        run_id: String,
        #[arg(long)]
        head: String,
    },
    /// Subscribe to an existing JetStream pull consumer of verified GitHub deliveries.
    Listen {
        #[command(flatten)]
        execution: Execution,
        #[arg(long)]
        stream: String,
        #[arg(long)]
        consumer: String,
        #[arg(long)]
        subject: String,
        #[arg(long)]
        once: bool,
    },
    /// Read a private run result.
    Output {
        #[arg(long)]
        journal: PathBuf,
        run_id: String,
    },
    /// Supply a confirmed result on stdin after stopping the worker and checking an interrupted call.
    Reconcile {
        #[arg(long)]
        journal: PathBuf,
        run_id: String,
        occurrence: String,
    },
}

fn read_stdin(limit: u64) -> Result<String> {
    let mut text = String::new();
    std::io::stdin().take(limit + 1).read_to_string(&mut text)?;
    ensure!(text.len() as u64 <= limit, "input exceeds size limit");
    Ok(text)
}

struct Worker {
    recipe: recipe::Recipe,
    host: Host,
    checkout: Option<PathBuf>,
    journal: Journal,
    revision: String,
}

impl Execution {
    fn open(self) -> Result<Worker> {
        let recipe = recipe::load(&self.recipe)?;
        let host: Host = serde_json::from_slice(&fs::read(self.agents)?)?;
        host.admit(&recipe.nodes)?;
        let checkout = self.checkout.map(std::fs::canonicalize).transpose()?;
        let revision = serde_json::to_string(&(&host, &checkout))?;
        Ok(Worker {
            recipe,
            host,
            checkout,
            revision,
            journal: Journal::open(&self.journal)?,
        })
    }
}

impl Worker {
    fn handle(&self, start: Start<'_>, print_result: bool) -> Result<()> {
        let outcome = self
            .journal
            .start_with_diff(&self.recipe, start, &self.revision, &self.host, |event| {
                patch::read(self.checkout.as_deref().context("git.diff requires --checkout")?, event)
            })?;
        if print_result {
            println!("{}", serde_json::to_string(&outcome)?);
        } else if let Some(outcome) = outcome {
            println!("{}", outcome.run_id);
        }
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().action {
        Action::Validate { recipe } => {
            recipe::load(&recipe)?;
        }
        Action::Output { journal, run_id } => {
            println!(
                "{}",
                Journal::open(&journal)?.output(&run_id)?.context("run incomplete")?
            );
        }
        Action::Reconcile {
            journal,
            run_id,
            occurrence,
        } => {
            Journal::open(&journal)?.reconcile(&run_id, &occurrence, &read_stdin(1_048_576)?)?;
        }
        Action::Run { execution, id, inputs } => {
            execution.open()?.handle(
                Start::Manual {
                    id: &id,
                    inputs: serde_json::from_str::<Value>(&inputs)?,
                },
                true,
            )?;
        }
        Action::Event {
            execution,
            approve_head,
            delivery,
        } => {
            let event: Event = serde_json::from_str(&read_stdin(32 * 1024 * 1024)?)?;
            ensure!(delivery.is_none_or(|id| id == event.id), "approval delivery mismatch");
            execution.open()?.handle(
                Start::Delivery {
                    event: &event,
                    approved_head: approve_head.as_deref(),
                },
                true,
            )?;
        }
        Action::Approvals { journal } => {
            println!("{}", serde_json::to_string(&Journal::open(&journal)?.approvals()?)?);
        }
        Action::Approve {
            execution,
            run_id,
            head,
        } => {
            let worker = execution.open()?;
            let event = worker.journal.pending(&run_id, &worker.recipe, &worker.revision)?;
            worker.handle(
                Start::Delivery {
                    event: &event,
                    approved_head: Some(&head),
                },
                true,
            )?;
        }
        Action::Listen {
            execution,
            stream,
            consumer,
            subject,
            once,
        } => {
            let worker = execution.open()?;
            ensure!(worker.recipe.on.is_some(), "missing event binding");
            let client = connect(&NatsConfig::from_env(&SystemEnv), Duration::from_secs(10)).await?;
            let js = async_nats::jetstream::new(client);
            stream::consume(
                &js,
                &stream,
                &consumer,
                &subject,
                |event| {
                    match worker
                        .journal
                        .queue_if_needed(&worker.recipe, &event, &worker.revision)?
                    {
                        QueueDecision::Completed => return Ok(()),
                        QueueDecision::Pending { id, sha } => {
                            eprintln!("fork approval required for run {id} head {sha}");
                            return Ok(());
                        }
                        QueueDecision::Dispatch => {}
                    }
                    worker.handle(
                        Start::Delivery {
                            event: &event,
                            approved_head: None,
                        },
                        false,
                    )
                },
                once,
            )
            .await?;
        }
    }
    Ok(())
}
