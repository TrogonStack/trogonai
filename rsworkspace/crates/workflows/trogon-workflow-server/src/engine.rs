use crate::catalog::Catalog;
use anyhow::{Result, ensure};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use trogon_workflows::{
    activation::{Connector, Envelope},
    host::Host,
    journal::Journal,
};
mod polling;
mod reviews;
pub use polling::Commands;
pub use reviews::GitHubSettings;

pub struct Engine {
    pub catalog: Catalog,
    pub connector: Arc<dyn Connector + Send + Sync>,
    reviews: Option<reviews::Reviews>,
    journal: Journal,
    binary: PathBuf,
    commands: Commands,
}

impl Engine {
    pub fn open(
        root: &Path,
        tenant: &str,
        host: Host,
        binary: PathBuf,
        github: Option<GitHubSettings>,
    ) -> Result<Self> {
        let reviews = github.map(GitHubSettings::connect).transpose()?;
        let connector: Arc<dyn Connector + Send + Sync> = match &reviews {
            Some(github) => github.client.clone(),
            None => Arc::new(Envelope),
        };
        let identity = serde_json::to_value((
            connector.identity(),
            reviews.as_ref().and_then(|r| r.workflow.as_ref()),
            &binary,
        ))?;
        let catalog = Catalog::open(root, tenant, host, identity)?;
        std::fs::create_dir_all(catalog.home.join("agent"))?;
        std::fs::create_dir_all(catalog.home.join("watch"))?;
        let journal = Journal::open(&catalog.home.join("runs.sqlite"))?;
        Ok(Self {
            catalog,
            connector,
            reviews,
            journal,
            binary,
            commands: Commands::default(),
        })
    }
}

mod controls;
mod deliveries;
mod sessions;
use crate::catalog::{self, Answer, Job, Trigger, Work};
use anyhow::Context;
use rusqlite::params;
use trogon_workflows::journal::{Decision, InteractionKind, QueueDecision, RunState, RunStatus, Start};

impl Engine {
    pub fn tick(&self) -> Result<bool> {
        for id in self.journal.expired_watches()? {
            self.catalog.lock()?.execute(
                "UPDATE jobs SET status='queued' WHERE id=?1 AND status IN ('waiting','approval')",
                [id],
            )?;
        }
        let Some(job) = self.catalog.claim()? else {
            return Ok(false);
        };
        if self.execute(&job).is_err() {
            let (revision, message) = if matches!(job.work, Work::Publish(_)) {
                (
                    String::new(),
                    "Review decision failed. Check the durable receipt and GitHub before taking further action.",
                )
            } else if job.profile != self.catalog.profile {
                (
                    catalog::revision(),
                    "Restore the original execution profile before resuming.",
                )
            } else {
                (
                    catalog::revision(),
                    "Execution failed. Check the worker configuration and reconcile uncertain sessions before resuming.",
                )
            };
            let mut db = self.catalog.lock()?;
            let tx = db.transaction()?;
            tx.execute(
                "UPDATE jobs SET status='failed',decision=?2,error=?3 WHERE id=?1",
                params![job.id, revision, message],
            )?;
            catalog::audit(&tx, "worker", "failed", &job.id, &revision)?;
            tx.commit()?;
        }
        Ok(true)
    }

    fn execute(&self, job: &Job) -> Result<()> {
        ensure!(self.catalog.profile == job.profile, "execution profile changed");
        self.catalog.host.admit(&job.plan.nodes)?;
        let sessions = sessions::Sessions {
            engine: self,
            run: &job.id,
        };
        sessions.restore_reconciled()?;
        let state = match &job.work {
            Work::Start | Work::Approved(_) => {
                let start = match &job.trigger {
                    Trigger::Manual { id, inputs } => Start::Manual {
                        id,
                        inputs: inputs.clone(),
                    },
                    Trigger::Delivery(event) => {
                        let approved_revision = if let Work::Approved(revision) = &job.work {
                            Some(revision.as_str())
                        } else {
                            if let QueueDecision::Pending { .. } =
                                self.journal.queue_if_needed(&job.plan, event, &job.profile)?
                            {
                                return self.project(job, self.journal.inspect(&job.id)?);
                            }
                            None
                        };
                        Start::Delivery {
                            event,
                            approved_revision,
                        }
                    }
                };
                let connector: &dyn Connector = match &job.trigger {
                    Trigger::Delivery(event) if crate::schedule::is_occurrence(event) => &crate::schedule::Scheduler,
                    _ => self.connector.as_ref(),
                };
                let result = self
                    .journal
                    .handle(&job.plan, start, &job.profile, &sessions, connector);
                // A replay after a lost catalog update no longer carries the original input error.
                if result.is_err()
                    && matches!(job.trigger, Trigger::Delivery(_))
                    && let Ok(state) = self.journal.inspect(&job.id)
                    && state.status == RunStatus::Rejected
                {
                    return self.project(job, state);
                }
                result?.context("unmatched event")?
            }
            Work::Publish(accepted) => return self.publish(job, *accepted),
            other => {
                match other {
                    Work::Decide {
                        occurrence,
                        revision,
                        answer,
                    } => {
                        let current = self.journal.inspect(&job.id)?;
                        if current
                            .pending
                            .iter()
                            .any(|i| i.occurrence == *occurrence && i.revision == *revision)
                        {
                            let decision = match answer {
                                Answer::Accept => Decision::Approve,
                                Answer::Decline => Decision::Reject,
                                Answer::Text(value) => Decision::Input(value.clone()),
                            };
                            self.journal.decide(&job.id, occurrence, revision, decision)?;
                        }
                        if matches!(answer, Answer::Decline) {
                            return self.project(job, self.journal.inspect(&job.id)?);
                        }
                    }
                    Work::Signal {
                        occurrence,
                        revision,
                        event,
                    } => {
                        if let Err(error) = self.journal.signal(&job.id, occurrence, revision, event)
                            && !self.journal.watch_expired(&job.id, occurrence, revision)?
                        {
                            return Err(error);
                        }
                    }
                    _ => {}
                }
                self.journal.rerun(&job.id, &job.plan, &job.profile, &sessions)?
            }
        };
        self.project(job, state)
    }

    fn project(&self, job: &Job, state: RunState) -> Result<()> {
        ensure!(state.run_id == job.id, "unexpected journal identity");
        let mut db = self.catalog.lock()?;
        // A control may have paused the run since the worker reached this wait.
        let state = if state.status == RunStatus::Waiting {
            self.journal.inspect(&job.id)?
        } else {
            state
        };
        let output = state.output.unwrap_or_default();
        let mut revision = catalog::revision();
        let (status, subject) = match state.status {
            RunStatus::Running => anyhow::bail!("run did not settle"),
            RunStatus::Completed => self.completion(job, &output)?,
            RunStatus::Paused => ("paused", String::new()),
            RunStatus::Rejected => ("rejected", String::new()),
            RunStatus::Waiting => {
                let item = controls::targeted(&state.pending)?;
                match &item.kind {
                    InteractionKind::Approval { prompt } => ("approval", prompt.clone()),
                    InteractionKind::Delivery { subject } => ("approval", format!("{subject} at {}", item.revision)),
                    InteractionKind::Completion { output, .. } => ("waiting", output.clone()),
                    InteractionKind::RepeatLimit => ("approval", "Continue after reaching the repeat limit?".into()),
                    InteractionKind::Watch { handler, .. } => {
                        revision.clear();
                        (
                            "waiting",
                            format!(
                                "Waiting for watch.{handler} at {} revision {}",
                                item.occurrence, item.revision
                            ),
                        )
                    }
                }
            }
        };
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE jobs SET status=?2,subject=?3,decision=?4,output=?5,work=?6 WHERE id=?1",
            params![
                job.id,
                status,
                subject,
                revision,
                output,
                serde_json::to_string(&Work::Continue)?
            ],
        )?;
        self.schedule(&tx, &job.id, &state.pending)?;
        catalog::audit(&tx, "worker", status, &job.id, &revision)?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests;
