use std::path::PathBuf;
use std::time::Duration;
use std::{
    fs,
    io::{Read, Write},
};

use crate::activation::{Connector, Event};
use crate::host::{AgentDispatch, Host};
use crate::journal::{Decision, Journal, QueueDecision, Start};
use crate::{recipe, stream};
use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde_json::Value;
use trogon_nats::{NatsConfig, connect, jetstream::ClaimBucket};
use trogon_std::env::SystemEnv;

#[derive(Args)]
pub struct Cli {
    /// Trusted include directories in lookup order. Repeat to add more.
    #[arg(long, global = true)]
    recipe_dir: Vec<PathBuf>,
    /// Trusted directory for bundled://name includes.
    #[arg(long, global = true)]
    bundle_dir: Option<PathBuf>,
    #[command(subcommand)]
    action: Action,
}

#[derive(clap::Args)]
struct Execution {
    recipe: PathBuf,
    #[arg(long)]
    agents: PathBuf,
    #[arg(long)]
    journal: PathBuf,
}

#[derive(Args)]
struct Target {
    #[arg(long)]
    journal: PathBuf,
    #[arg(long)]
    run_id: String,
}

#[derive(Args)]
struct Pending {
    #[command(flatten)]
    target: Target,
    #[arg(long)]
    occurrence: String,
    #[arg(long)]
    revision: String,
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
        #[arg(long)]
        id: String,
    },
    /// List queued deliveries that still need a decision or reconciliation.
    Approvals {
        #[arg(long)]
        journal: PathBuf,
    },
    /// Execute one queued delivery after checking its immutable revision.
    Approve {
        #[command(flatten)]
        execution: Execution,
        #[arg(long)]
        run_id: String,
        #[arg(long)]
        revision: String,
        /// Omit for a pending delivery.
        #[arg(long)]
        occurrence: Option<String>,
    },
    /// Inspect state and outstanding interactions.
    Inspect(Target),
    /// Suspend new dispatches. Active calls may still finish.
    Pause(Target),
    /// Clear an operator pause and replay from saved inputs.
    Resume {
        #[command(flatten)]
        execution: Execution,
        #[arg(long)]
        run_id: String,
    },
    /// Reject the exact interaction or delivery (occurrence /).
    Reject(Pending),
    /// Supply guidance on stdin for an interactive step.
    Input(Pending),
    /// Record a verified watch event envelope from stdin.
    Signal(Pending),
    /// Subscribe to an existing JetStream pull consumer of verified deliveries.
    Listen {
        #[command(flatten)]
        execution: Execution,
        #[arg(long)]
        stream: String,
        #[arg(long)]
        consumer: String,
        #[arg(long)]
        subject: String,
        /// Existing read-only bucket for verified deliveries that exceed the inline limit.
        #[arg(long, value_parser = |name: &str| ClaimBucket::new(name))]
        claim_bucket: Option<ClaimBucket>,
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
        /// Release this exact attempt only after independently verifying the agent never started.
        #[arg(long, requires = "evidence")]
        not_started: Option<i64>,
        /// Record why it is safe to release the reservation.
        #[arg(long, requires = "not_started")]
        evidence: Option<String>,
    },
}

fn read_stdin(limit: u64) -> Result<String> {
    let mut text = String::new();
    std::io::stdin().take(limit + 1).read_to_string(&mut text)?;
    ensure!(text.len() as u64 <= limit, "input exceeds size limit");
    Ok(text)
}

struct Worker<'a> {
    recipe: recipe::Recipe,
    host: Host,
    connector: &'a dyn Connector,
    journal: Journal,
    revision: String,
}

impl Execution {
    fn open<'a>(self, connector: &'a dyn Connector, paths: &recipe::RecipePaths) -> Result<Worker<'a>> {
        let recipe = paths.load(&self.recipe)?;
        let host: Host = serde_json::from_slice(&fs::read(self.agents)?)?;
        host.admit(&recipe.nodes)?;

        let revision = serde_json::to_string(&(&host, connector.identity()))?;
        Ok(Worker {
            recipe,
            host,
            connector,
            revision,
            journal: Journal::open(&self.journal)?,
        })
    }
}

impl Worker<'_> {
    fn resume(&self, id: &str, approval: Option<(&str, &str)>) -> Result<()> {
        let manual = self.journal.manual_run(id, &self.recipe, &self.revision)?;
        if let Some((key, revision)) = approval {
            self.journal.decide(id, key, revision, Decision::Approve)?;
        } else {
            self.journal.resume(id)?;
        }
        let runner = AgentDispatch::for_resume(&self.host, manual);
        let state = self.journal.rerun(id, &self.recipe, &self.revision, &runner)?;
        writeln!(std::io::stdout(), "{}", serde_json::to_string(&state)?)?;
        Ok(())
    }

    fn deliver(&self, event: Event, print_result: bool) -> Result<()> {
        match self.journal.queue_if_needed(&self.recipe, &event, &self.revision)? {
            QueueDecision::Completed | QueueDecision::Ignore => Ok(()),
            QueueDecision::Pending { id, .. } => {
                writeln!(std::io::stderr(), "approval required for run {id}")?;
                Ok(())
            }
            QueueDecision::Dispatch => self.handle(
                Start::Delivery {
                    event: &event,
                    approved_revision: None,
                },
                print_result,
            ),
        }
    }

    fn handle(&self, start: Start<'_>, print_result: bool) -> Result<()> {
        let runner = AgentDispatch::for_start(&self.host, &start);
        let outcome = self
            .journal
            .handle(&self.recipe, start, &self.revision, &runner, self.connector)?;
        if print_result {
            writeln!(std::io::stdout(), "{}", serde_json::to_string(&outcome)?)?;
        } else if let Some(outcome) = outcome {
            writeln!(std::io::stdout(), "{}", outcome.run_id)?;
        }
        Ok(())
    }
}

fn print_state(journal: &Journal, id: &str) -> Result<()> {
    writeln!(std::io::stdout(), "{}", serde_json::to_string(&journal.inspect(id)?)?)?;
    Ok(())
}

impl Cli {
    pub async fn run(self, connector: impl Connector) -> Result<()> {
        let paths = recipe::RecipePaths {
            search: self.recipe_dir,
            bundled: self.bundle_dir,
        };
        match self.action {
            Action::Validate { recipe } => {
                paths.load(&recipe)?;
            }
            Action::Output { journal, run_id } => {
                writeln!(
                    std::io::stdout(),
                    "{}",
                    Journal::open(&journal)?.output(&run_id)?.context("run incomplete")?
                )?;
            }
            Action::Reconcile {
                journal,
                run_id,
                occurrence,
                not_started,
                evidence,
            } => {
                let journal = Journal::open(&journal)?;
                if let Some(attempt) = not_started {
                    journal.release(&run_id, &occurrence, attempt, &evidence.context("missing evidence")?)?;
                } else {
                    journal.reconcile(&run_id, &occurrence, &read_stdin(1_048_576)?)?;
                }
            }
            Action::Run { execution, id, inputs } => {
                execution.open(&connector, &paths)?.handle(
                    Start::Manual {
                        id: &id,
                        inputs: serde_json::from_str::<Value>(&inputs)?,
                    },
                    true,
                )?;
            }
            Action::Event { execution, id } => {
                let body = read_stdin(32 * 1024 * 1024)?;
                let worker = execution.open(&connector, &paths)?;
                if let Some(event) = connector.decode(&id, &async_nats::HeaderMap::new(), body.as_bytes())? {
                    ensure!(event.id == id, "connector changed the delivery ID");
                    worker.deliver(event, true)?;
                }
            }
            Action::Approvals { journal } => {
                writeln!(
                    std::io::stdout(),
                    "{}",
                    serde_json::to_string(&Journal::open(&journal)?.approvals()?)?
                )?;
            }
            Action::Inspect(target) => print_state(&Journal::open(&target.journal)?, &target.run_id)?,
            Action::Pause(target) => {
                let journal = Journal::open(&target.journal)?;
                journal.pause(&target.run_id)?;
                print_state(&journal, &target.run_id)?;
            }
            Action::Resume { execution, run_id } => {
                let worker = execution.open(&connector, &paths)?;
                worker.resume(&run_id, None)?;
            }
            Action::Reject(pending) => {
                let journal = Journal::open(&pending.target.journal)?;
                journal.decide(
                    &pending.target.run_id,
                    &pending.occurrence,
                    &pending.revision,
                    Decision::Reject,
                )?;
                print_state(&journal, &pending.target.run_id)?;
            }
            Action::Signal(pending) => {
                let journal = Journal::open(&pending.target.journal)?;
                let event = serde_json::from_str(&read_stdin(2 * 1024 * 1024)?)?;
                journal.signal(&pending.target.run_id, &pending.occurrence, &pending.revision, &event)?;
                print_state(&journal, &pending.target.run_id)?;
            }
            Action::Input(pending) => {
                let journal = Journal::open(&pending.target.journal)?;
                journal.decide(
                    &pending.target.run_id,
                    &pending.occurrence,
                    &pending.revision,
                    Decision::Input(read_stdin(1024 * 1024)?),
                )?;
                print_state(&journal, &pending.target.run_id)?;
            }
            Action::Approve {
                execution,
                run_id,
                revision,
                occurrence,
            } => {
                let worker = execution.open(&connector, &paths)?;
                if let Some(occurrence) = occurrence {
                    return worker.resume(&run_id, Some((&occurrence, &revision)));
                }
                let event = worker.journal.pending(&run_id, &worker.recipe, &worker.revision)?;
                worker.handle(
                    Start::Delivery {
                        event: &event,
                        approved_revision: Some(&revision),
                    },
                    true,
                )?;
            }
            Action::Listen {
                execution,
                stream,
                consumer,
                subject,
                claim_bucket,
                once,
            } => {
                let worker = execution.open(&connector, &paths)?;
                ensure!(worker.recipe.on.is_some(), "missing event binding");
                let client = connect(&NatsConfig::from_env(&SystemEnv), Duration::from_secs(10)).await?;
                let js = async_nats::jetstream::new(client);
                stream::consume(
                    &js,
                    stream::Subscription {
                        stream: &stream,
                        consumer: &consumer,
                        subject: &subject,
                        claim_bucket,
                    },
                    &connector,
                    |event| worker.deliver(event, false),
                    once,
                )
                .await?;
            }
        }
        Ok(())
    }
}
