//! Resume a bounded Scheduler release against the retained project history.
use std::path::PathBuf;

use serde::Serialize;

/// Trusted operator inputs. The browser cannot supply paths, receipts or identities.
#[derive(clap::Args, Clone, Debug)]
pub struct Options {
    /// Private local target directory.
    #[arg(long)]
    pub root: PathBuf,
    /// Scheduler component bytes to check, install and route.
    #[arg(long)]
    pub component: Option<PathBuf>,
    /// Operator directory with trusted public keys, a pinned issuer, source receipt and signed output.
    #[arg(long, conflicts_with_all=["rehearsal", "component", "source"])]
    pub release_dir: Option<PathBuf>,
    /// Separately committed and proved Scheduler candidate checkout.
    #[arg(long, requires = "release_dir")]
    pub checkout: Option<PathBuf>,
    /// Producer evidence directory.
    #[arg(long, default_value = ".trogonai/verification/evidence")]
    pub evidence: PathBuf,
    /// Scheduler journal receipt digest.
    #[arg(long)]
    pub design: String,
    /// Scheduler source proof receipt digest.
    #[arg(long)]
    pub source: Option<String>,
    /// Verified Atlas, Board and harness run directory.
    #[arg(long)]
    pub products: Option<PathBuf>,
    /// Restrict this run to an isolated rehearsal project.
    #[arg(long)]
    pub rehearsal: bool,
    /// Inject a labeled incident after local routing in a rehearsal.
    #[arg(long)]
    pub incident: bool,
    /// Expected independent reviewer. Live commands require the reviewer's broker grant.
    #[arg(long)]
    pub reviewer: Option<String>,
    /// Advance exactly the named rehearsal review.
    #[arg(long)]
    pub approve: Option<String>,
}

/// Where the workflow stopped and the action needed to resume.
#[derive(Serialize, Debug)]
pub struct Progress {
    pub stage: String,
    pub next: String,
    pub position: u64,
    pub role: Option<String>,
    pub reviewer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<build::Request>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_ref: Option<String>,
}

mod build;
mod constants;
mod evidence;
mod input;
mod release;
pub mod repository;
pub mod route;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use anyhow::{Context as _, Result, ensure};
use constants::{CHANGE, RELEASE, TARGET};
use input::{Evidence, Inputs, digest};
use prost::Message;

use crate::{
    Journal, Principal, Project, Repository, Service,
    jetstream::JetStreamJournal,
    now, owner, valid_token,
    wire::{
        command::Action, decision::Outcome, lifecycle_command::Action as Change, proof_command::Action as Proof, *,
    },
};

struct Run<'a> {
    store: &'a JetStreamJournal,
    service: Service<JetStreamJournal>,
    project: &'a str,
    options: &'a Options,
    inputs: Inputs,
    reviewer: &'a str,
    prior: BTreeMap<String, Decision>,
    pins: BTreeMap<String, ObjectPin>,
    deadline: u64,
}

fn lifecycle(action: Change) -> Action {
    Action::Lifecycle(LifecycleCommand { action: Some(action) })
}

fn proof(action: Proof) -> Action {
    Action::Proof(ProofCommand {
        revision: 1,
        action: Some(action),
    })
}

/// Continue one release. Previously accepted steps must match the original actor and command bytes.
pub async fn run(store: &JetStreamJournal, project: &str, options: &Options) -> Result<Progress> {
    ensure!(
        valid_token(project) && options.rehearsal == project.starts_with("rehearsal-"),
        "rehearsals require a dedicated rehearsal- project"
    );
    ensure!(
        options.rehearsal || (options.approve.is_none() && !options.incident && options.products.is_some()),
        "live projects require product readback and separate broker-authorized reviews"
    );
    let reviewer = options
        .reviewer
        .as_deref()
        .context("supply an independent --reviewer")?;
    ensure!(
        valid_token(reviewer) && !reviewer.starts_with("workflow-") && !reviewer.starts_with("rehearsal-"),
        "reviewer must have an independent identity"
    );
    ensure!(
        if options.rehearsal {
            options.checkout.is_none()
                && options.release_dir.is_none()
                && options.component.is_some()
                && options.source.is_some()
        } else {
            options.checkout.is_some()
                && options.release_dir.is_some()
                && options.component.is_none()
                && options.source.is_none()
        },
        "supply --checkout and --release-dir for signed releases, or --component and --source for a rehearsal"
    );
    let inputs = {
        let opts = options.clone();
        let name = project.to_owned();
        let reviewer = reviewer.to_owned();
        tokio::task::spawn_blocking(move || Inputs::load(&opts, &name, &reviewer)).await??
    };
    let records = store.read(project).await?;
    let state = Project::replay(project, &records)?;
    let mut prior = BTreeMap::new();
    for row in records {
        let decision = Decision::decode(row.bytes.as_slice())?;
        prior.insert(decision.id.clone(), decision);
    }
    ensure!(
        state.position == 0 || (prior.contains_key("wf-register") && state.policy == inputs.policy),
        "project already exists or workflow inputs changed"
    );
    if !options.rehearsal && inputs.submission.is_some() {
        let request = prior.get("wf-request").context("implementation was not requested")?;
        ensure!(
            inputs.submission.as_ref().and_then(|s| s.request_ref.as_deref())
                == Some(request_id(store, request).as_str()),
            "assignment differs from the committed implementation request"
        );
    }
    let mut session = Run {
        store,
        service: Service::new(store.clone()),
        project,
        options,
        inputs,
        reviewer,
        prior,
        pins: state.pins.into_values().map(|pin| (pin.digest.clone(), pin)).collect(),
        deadline: 0,
    };
    session.register().await?;
    session.advance().await
}

fn request_id(store: &JetStreamJournal, request: &Decision) -> String {
    digest(&[store.incarnation().as_bytes(), &request.encode_to_vec()].concat())
}

impl Progress {
    fn pending(stage: &str, next: String, position: u64) -> Self {
        Self {
            stage: stage.into(),
            next,
            position,
            role: None,
            reviewer: None,
            review: None,
            build: None,
            request_ref: None,
        }
    }

    fn source_proof(position: u64, request: &Decision, request_ref: &str) -> Result<Self> {
        ensure!(
            request.position == position,
            "review the changed project before recovering the source proof"
        );
        let mut stop = Self::pending(
            "source-proof",
            "Check the committed Harness edit and recover its Scheduler source proof.".into(),
            position,
        );
        stop.request_ref = Some(request_ref.to_owned());
        Ok(stop)
    }
}

impl Run<'_> {
    fn actor(&self, name: &str) -> String {
        if name == "reviewer" {
            return self.reviewer.into();
        }
        let prefix = if self.options.rehearsal {
            "rehearsal"
        } else {
            "workflow"
        };
        format!("{prefix}-{name}")
    }

    fn done(&self, label: &str) -> bool {
        self.prior.contains_key(&format!("wf-{label}"))
    }

    async fn pin(&self, data: &[u8]) -> Result<ObjectPin> {
        if let Some(pin) = self.pins.get(&digest(data)) {
            self.store.verify_pin(self.project, pin).await?;
            return Ok(pin.clone());
        }
        Ok(self.store.stage(self.project, data).await?.into())
    }

    async fn register(&mut self) -> Result<()> {
        let products = &self.inputs.products;
        let registration = Action::RegisterProject(RegisterProject {
            name: self.project.into(),
            source_scope: products.source_ref.clone(),
            policy: self.inputs.policy.clone(),
        });
        let mut pins = vec![self.pin(&serde_json::to_vec(products)?).await?];
        if let Some(root) = &self.inputs.root_digest
            && self.prior.get("wf-register").is_none_or(|row| row.pins.len() > 1)
        {
            pins.push(self.pin(root.as_bytes()).await?);
        }
        self.send("register", "scope", "owner", registration, pins).await?;
        let start = match self.prior.get("wf-register") {
            Some(original) => original.decided_at,
            None => {
                let records = self.store.read(self.project).await?;
                let first = records.first().context("missing registration")?;
                Decision::decode(first.bytes.as_slice())?.decided_at
            }
        };
        self.deadline = start.checked_add(86_400).context("clock overflow")?;
        Ok(())
    }

    async fn progress(&self, stage: &str, next: String) -> Result<Progress> {
        Ok(Progress::pending(
            stage,
            next,
            self.service.load(self.project).await?.position,
        ))
    }

    async fn prepare(
        &self,
        label: &str,
        key: &str,
        actor: &str,
        action: Action,
        pins: Vec<ObjectPin>,
    ) -> Result<Option<Command>> {
        let id = format!("wf-{label}");
        let (kind, role) = owner(&action)?;
        let previous = self.prior.get(&id);
        let expected_version = if let Some(d) = previous {
            ensure!(
                matches!(d.outcome, Some(Outcome::Accepted(_))),
                "prior workflow step {label} was refused"
            );
            d.version.checked_sub(1).context("invalid decision version")?
        } else {
            self.service.load(self.project).await?.version(kind, key)
        };
        let command = Command {
            project: self.project.into(),
            id,
            key: key.into(),
            kind: kind.into(),
            expected_version,
            correlation: CHANGE.into(),
            cause: label.into(),
            pins,
            action: Some(action),
        };
        if let Some(previous) = previous {
            let authority = Principal {
                project: self.project,
                actor: &self.actor(actor),
                role,
            };
            let command = if let Some(trust) = &self.inputs.trust
                && matches!(actor, "verifier" | "reviewer")
            {
                crate::review::Request::new(
                    self.store,
                    &self.inputs.policy,
                    previous.previous_sequence,
                    authority.actor,
                    role,
                    command,
                )
                .recover(self.store, trust.signer(role), previous)
                .await?
            } else {
                command
            };
            ensure!(
                previous.actor == authority.actor
                    && previous.role == role
                    && previous.intent == authority.admit(&command)?,
                "recorded {label} differs from expected workflow intent"
            );
            return Ok(None);
        }
        Ok(Some(command))
    }

    async fn submit(&self, actor: &str, command: &Command) -> Result<()> {
        let (_, role) = owner(command.action.as_ref().context("empty workflow action")?)?;
        let principal = Principal {
            project: self.project,
            actor: &self.actor(actor),
            role,
        };
        let receipt = self.service.submit(principal, command).await?;
        ensure!(
            receipt.refusal.is_empty(),
            "{} refused: {}",
            command.id,
            receipt.refusal
        );
        Ok(())
    }

    async fn send(&self, label: &str, key: &str, actor: &str, action: Action, pins: Vec<ObjectPin>) -> Result<()> {
        if let Some(cmd) = self.prepare(label, key, actor, action, pins).await? {
            self.submit(actor, &cmd).await?;
        }
        Ok(())
    }

    async fn review(
        &self,
        gate: &str,
        label: &str,
        key: &str,
        action: Action,
        pins: Vec<ObjectPin>,
    ) -> Result<Option<Progress>> {
        let (_, role) = owner(&action)?;
        let actor = if role == "verifier" { "verifier" } else { "reviewer" };
        let Some(command) = self.prepare(label, key, actor, action, pins).await? else {
            return Ok(None);
        };
        if self.options.rehearsal && (role == "verifier" || self.options.approve.as_deref() == Some(gate)) {
            self.submit(actor, &command).await?;
            return Ok(None);
        }
        let next = if self.options.rehearsal {
            format!("Review the recorded packet, then resume with --approve {gate}")
        } else {
            format!(
                "{} must inspect and submit {} with an independent {role} grant",
                self.actor(actor),
                command.id
            )
        };
        let mut stop = self.progress(gate, next).await?;
        if !self.options.rehearsal {
            let state = self.service.load(self.project).await?;
            ensure!(
                state.position == stop.position && state.policy == self.inputs.policy,
                "refresh changed project"
            );
            stop.review = Some(
                crate::review::Request::new(
                    self.store,
                    &self.inputs.policy,
                    state.head,
                    &self.actor(actor),
                    role,
                    command,
                )
                .document()?,
            );
        }
        stop.reviewer = Some(self.actor(actor));
        stop.role = Some(role.into());
        Ok(Some(stop))
    }

    async fn advance(&self) -> Result<Progress> {
        let products = &self.inputs.products;
        self.send(
            "open",
            CHANGE,
            "author",
            lifecycle(Change::OpenChange(OpenChange {
                design_ref: products.design_ref.clone(),
                gate_ref: self.inputs.policy.clone(),
                policy_ref: self.inputs.policy.clone(),
                design_claims: vec!["design-proof".into()],
                implementation_claims: vec!["source-proof".into()],
                ..Default::default()
            })),
            vec![],
        )
        .await?;
        if let Some(stop) = self.verify("design", &products.design_ref, &self.inputs.design).await? {
            return Ok(stop);
        }
        if let Some(stop) = self
            .review(
                "design-review",
                "approve-design",
                CHANGE,
                lifecycle(Change::ApproveDesign(ApproveDesign {
                    design_ref: products.design_ref.clone(),
                    approval_ref: self.reference("design-review"),
                })),
                vec![],
            )
            .await?
        {
            return Ok(stop);
        }
        self.request_implementation().await?;
        let Some(patch) = &self.inputs.submission else {
            ensure!(
                !self.done("begin-board"),
                "previously imported product submission is missing"
            );
            let mut stop = self
                .progress(
                    "implementation",
                    "Run the approved Board and Harness assignment, then resume with the same product directory".into(),
                )
                .await?;
            if !self.options.rehearsal {
                let records = self.store.read(self.project).await?;
                let request = Decision::decode(
                    records
                        .last()
                        .context("implementation request missing")?
                        .bytes
                        .as_slice(),
                )?;
                ensure!(
                    request.id == "wf-request" && request.position == stop.position,
                    "review the changed project before launching implementation"
                );
                stop.request_ref = Some(request_id(self.store, &request));
            }
            return Ok(stop);
        };
        let Some(source) = &self.inputs.source else {
            ensure!(!self.done("begin-board"), "source receipt disappeared");
            return Progress::source_proof(
                self.service.load(self.project).await?.position,
                self.prior
                    .get("wf-request")
                    .context("implementation was not requested")?,
                patch.request_ref.as_deref().context("missing implementation request")?,
            );
        };
        self.import_submission(patch).await?;
        if let Some(stop) = self.verify("source", self.inputs.subject(), source).await? {
            return Ok(stop);
        }
        if let Some(stop) = self
            .review(
                "source-review",
                "accept-source",
                CHANGE,
                lifecycle(Change::AcceptSource(AcceptSource {
                    patch_ref: patch.patch_ref.clone(),
                    source_ref: self.inputs.subject().into(),
                    review_ref: self.reference("source-review"),
                    replay_ref: source.checked.receipt.clone(),
                })),
                vec![],
            )
            .await?
        {
            return Ok(stop);
        }
        self.release().await
    }

    fn reference(&self, purpose: &str) -> String {
        if !self.options.rehearsal
            && let Some(approval) = self.prior.get("wf-accept-source")
            && matches!(purpose, "plan" | "release-review")
        {
            return digest(&[purpose.as_bytes(), &approval.encode_to_vec()].concat());
        }
        digest(format!("{}:{}:{purpose}", self.project, self.inputs.policy).as_bytes())
    }
}
