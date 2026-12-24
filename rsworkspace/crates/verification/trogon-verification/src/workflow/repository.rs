//! Bind a repository run to one immutable report. Only the independent grant
//! writers may append the review decisions this command returns.
mod constants;
mod report;
mod steps;
#[cfg(test)]
mod tests;

use std::{collections::VecDeque, path::PathBuf};

use anyhow::{Context as _, Result, ensure};
use prost::Message;
use serde::Serialize;

use super::input::digest;
use crate::{
    Journal, Principal, Project, Repository, Service, Stored,
    jetstream::JetStreamJournal,
    now, owner, review,
    wire::{Command, Decision, ObjectPin, decision::Outcome},
};
use constants::VERIFIER;
use report::{Inputs, Keys};
use steps::Step;

#[derive(clap::Args, Clone)]
pub struct Options {
    /// Absolute path to the report next to the evidence directory.
    #[arg(long)]
    pub report: PathBuf,
    /// Account enrolled to review this repository.
    #[arg(long)]
    pub reviewer: String,
    /// Directory containing reviewer.pub and verifier.pub. Omit for proposals only.
    #[arg(long)]
    pub trust: Option<PathBuf>,
}

#[derive(Serialize)]
pub struct Progress {
    pub stage: &'static str,
    pub position: u64,
    pub claim: Option<String>,
    pub review: Option<String>,
    pub role: Option<&'static str>,
}

struct Run<'a> {
    store: &'a JetStreamJournal,
    project: &'a str,
    reviewer: &'a str,
    keys: Option<&'a Keys>,
    pending: VecDeque<Stored>,
    state: Project,
    registered_at: Option<u64>,
}

impl Run<'_> {
    async fn pin(&self, bytes: &[u8]) -> Result<ObjectPin> {
        if let Some(stored) = self.pending.front() {
            let row = Decision::decode(stored.bytes.as_slice())?;
            let [pin] = row.pins.as_slice() else {
                anyhow::bail!("missing repository evidence pin");
            };
            ensure!(pin.digest == digest(bytes), "repository evidence changed");
            self.store.verify_pin(self.project, pin).await?;
            return Ok(pin.clone());
        }
        Ok(self.store.stage(self.project, bytes).await?.into())
    }

    async fn execute(&mut self, claim: &str, step: Step) -> Result<Option<Progress>> {
        let (kind, role) = owner(&step.action)?;
        let actor = match role {
            "reviewer" => self.reviewer.to_owned(),
            "verifier" => VERIFIER.into(),
            _ => format!("workflow-{role}"),
        };
        let principal = Principal {
            project: self.project,
            actor: &actor,
            role,
        };
        let id = if kind == "project" {
            "repo-register".into()
        } else {
            format!("repo-{}-{claim}", step.stage)
        };
        let mut cmd = Command {
            project: self.project.into(),
            id,
            kind: kind.into(),
            expected_version: self.state.version(kind, &step.key),
            key: step.key,
            correlation: claim.into(),
            cause: step.stage.into(),
            action: Some(step.action),
            pins: step.pins,
        };
        let previous = self.pending.pop_front();
        let reviewed = matches!(role, "reviewer" | "verifier");
        if reviewed {
            let keys = self.keys.context("review identities were not enrolled")?;
            let request = review::Request::new(
                self.store,
                &self.state.policy,
                self.state.head,
                &actor,
                role,
                cmd.clone(),
            );
            if let Some(row) = &previous {
                let key = if role == "reviewer" {
                    &keys.reviewer
                } else {
                    &keys.verifier
                };
                cmd = request
                    .recover(self.store, key, &Decision::decode(row.bytes.as_slice())?)
                    .await?;
            } else {
                self.predict(principal, &cmd, now()?)?;
                return Ok(Some(Progress {
                    stage: step.stage,
                    claim: Some(claim.into()),
                    position: self.state.position,
                    role: Some(role),
                    review: Some(request.document()?),
                }));
            }
        }
        let stored = if let Some(row) = previous {
            row
        } else {
            self.predict(principal, &cmd, now()?)?;
            let receipt = Service::new(self.store.clone())
                .submit_at(principal, &cmd, Some(self.state.head))
                .await?;
            ensure!(receipt.refusal.is_empty(), "refused repository command");
            self.store
                .confirm_append(self.project, self.state.head, receipt.sequence)
                .await?
        };

        // Replay the expected command at its recorded time. An accepted-looking
        // event, a role label or an unrelated decision cannot skip a review.
        let decision = Decision::decode(stored.bytes.as_slice())?;
        let expected = self.predict(principal, &cmd, decision.decided_at)?;
        ensure!(
            decision == expected,
            "repository policy or decision history changed at {}",
            cmd.id
        );
        let decided_at = decision.decided_at;
        self.state.replay_one(self.project, &stored, decision)?;
        self.registered_at.get_or_insert(decided_at);
        Ok(None)
    }

    fn predict(&self, actor: Principal<'_>, cmd: &Command, time: u64) -> Result<Decision> {
        let row = self.state.prepare(actor, cmd, actor.admit(cmd)?, time)?;
        if let Some(Outcome::Refused(reason)) = row.outcome {
            anyhow::bail!("repository command {} refused: {reason}", cmd.id);
        }
        Ok(row)
    }

    async fn advance(&mut self, inputs: &Inputs) -> Result<Progress> {
        let report = self.pin(&inputs.bytes).await?;
        let commit = &inputs.report.commit;
        let registration = Step::register(self.project, commit, &inputs.policy, &report);
        self.execute("repository", registration).await?;
        let domain = format!("Git commit {commit}, tree {}", inputs.report.tree);
        let mut pins = Vec::new();
        for (check, bytes) in inputs.report.checks.iter().zip(&inputs.evidence) {
            let pin = self.pin(bytes).await?;
            self.execute(&check.id, check.propose(&domain, &report.digest, &pin))
                .await?;
            pins.push(pin);
        }
        if self.keys.is_some() {
            let deadline = self
                .registered_at
                .context("missing repository registration")?
                .checked_add(86_400)
                .context("invalid registration time")?;
            for (check, pin) in inputs.report.checks.iter().zip(&pins) {
                for step in check.steps(&inputs.policy, deadline, &report, pin) {
                    if let Some(stop) = self.execute(&check.id, step).await? {
                        return Ok(stop);
                    }
                }
                ensure!(
                    self.state.published(&check.id, &report.digest),
                    "repository guarantee unavailable"
                );
            }
        }
        Ok(Progress {
            stage: if self.keys.is_some() { "complete" } else { "submitted" },
            position: self.state.position,
            claim: None,
            review: None,
            role: None,
        })
    }
}

pub async fn run(store: &JetStreamJournal, project: &str, args: &Options) -> Result<Progress> {
    let inputs = {
        let name = project.to_owned();
        let options = args.clone();
        tokio::task::spawn_blocking(move || Inputs::load(&name, &options)).await??
    };
    let mut run = Run {
        store,
        project,
        reviewer: &args.reviewer,
        keys: inputs.keys.as_ref(),
        pending: store.read(project).await?.into(),
        state: Project::default(),
        registered_at: None,
    };
    let progress = run.advance(&inputs).await?;
    ensure!(
        run.pending.is_empty() && store.project_head(project).await? == run.state.head,
        "unexpected repository history or concurrent decision"
    );
    Ok(progress)
}
