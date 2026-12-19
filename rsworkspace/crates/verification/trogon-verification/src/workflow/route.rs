//! Revalidate a signed Scheduler release from the journal, without an operator checkout.
mod attest;
mod constants;
mod promotion;
mod serve;

use super::{
    build,
    constants::{BUILD, TARGET},
    input::{Products, Submission, Trust, digest, read_file},
};
use crate::{
    Journal, Project,
    jetstream::{Evidence, JetStreamJournal},
    now, review, target, valid_token,
    wire::{
        AuthorizeRoute, Command, Decision, ObjectPin, TargetReceipt, decision::Outcome, fact::Value,
        lifecycle_event::Fact as Event,
    },
};
use anyhow::{Context as _, Result, ensure};
use prost::Message;
use ssh_key::PublicKey;
use std::path::Path;

pub use promotion::{Prepare, prepare};
pub use serve::{Serve, serve};

struct History {
    state: Project,
    rows: Vec<Decision>,
}

impl History {
    async fn load(store: &JetStreamJournal, project: &str) -> Result<Self> {
        ensure!(
            !project.starts_with("rehearsal-"),
            "a rehearsal cannot authorize a route"
        );
        let records = store.read(project).await?;
        let state = Project::replay(project, &records)?;
        ensure!(state.route_eligible(), "release is incomplete or restricted");
        let rows = records
            .iter()
            .map(|r| Decision::decode(r.bytes.as_slice()))
            .collect::<Result<_, _>>()?;
        Ok(Self { state, rows })
    }

    fn workflow(&self, label: &str) -> Result<&Decision> {
        let id = format!("wf-{label}");
        self.rows
            .iter()
            .find(|d| d.id == id)
            .with_context(|| format!("missing {label}"))
    }
}

fn fact(row: &Decision) -> Result<&Value> {
    let Some(Outcome::Accepted(f)) = &row.outcome else {
        anyhow::bail!("decision not accepted")
    };
    f.value.as_ref().context("missing fact")
}

fn lifecycle_fact(row: &Decision) -> Result<&Event> {
    let Value::Lifecycle(event) = fact(row)? else {
        anyhow::bail!("expected lifecycle decision")
    };
    event.fact.as_ref().context("missing lifecycle event")
}

async fn object(store: &JetStreamJournal, project: &str, pin: &ObjectPin) -> Result<Vec<u8>> {
    store
        .retrieve(
            project,
            &Evidence {
                generation: pin.generation.clone(),
                length: pin.length,
                digest: pin.digest.clone(),
            },
        )
        .await
}

struct Release {
    publisher: PublicKey,
    route: TargetReceipt,
    build: attest::Build,
    base: String,
    candidate: String,
    position: u64,
    completion: String,
}

impl Release {
    async fn verify(store: &JetStreamJournal, history: &History, trust_dir: &Path) -> Result<Self> {
        let register = history.workflow("register")?;
        let project = &register.project;
        let [products_pin, root_pin] = &register.pins[..] else {
            anyhow::bail!("missing signed release inputs")
        };
        ensure!(
            products_pin.length <= 32768 && root_pin.length == 64,
            "invalid registration"
        );
        let products: Products = serde_json::from_slice(&object(store, project, products_pin).await?)?;
        let root = String::from_utf8(object(store, project, root_pin).await?)?;
        ensure!(
            products.project == *project && !products.rehearsal && products.provider == "harness",
            "expected the reviewed Harness submission"
        );
        let (trust, keys) = Trust::load(trust_dir, &products)?;
        let builder = review::public_key(&read_file(&trust_dir.join("builder.pub"), 8192)?)?;
        let publisher = review::public_key(&read_file(&trust_dir.join("publisher.pub"), 8192)?)?;
        ensure!(
            trust.independent(&publisher) && publisher.key_data() != builder.key_data(),
            "publisher must be independent"
        );
        let reviewer = &history.workflow("approve-release")?.actor;
        let design = history
            .workflow("design-submit")?
            .pins
            .first()
            .context("missing design receipt")?;
        let policy = digest(&serde_json::to_vec(&(
            "scheduler-signed-v2",
            reviewer,
            root,
            &products,
            &design.digest,
            keys,
            target::suite_digest(),
        ))?);
        ensure!(
            policy == history.state.policy && history.state.published("design-proof", &products.design_ref),
            "untrusted issuer, policy or design"
        );
        attest::approvals(store, history, &trust, reviewer).await?;
        let link = history
            .workflow("link")?
            .pins
            .first()
            .context("missing Board submission")?;
        ensure!(link.length <= 32768, "oversized submission");
        let patch: Submission = serde_json::from_slice(&object(store, project, link).await?)?;
        let subject = patch.candidate_ref.context("missing reviewed candidate")?;
        let candidate = patch.candidate_digest.context("missing candidate bytes")?;
        ensure!(
            history.state.published("source-proof", &subject)
                && candidate != products.resume_digest
                && patch.principal_id != *reviewer
                && patch.request_ref == Some(super::request_id(store, history.workflow("request")?)),
            "wrong assignment or source guarantee"
        );
        let source = history.workflow("accept-source")?;
        let Event::SourceAccepted(accepted) = lifecycle_fact(source)? else {
            anyhow::bail!("missing code review")
        };
        let Event::ReleaseApproved(approval) = lifecycle_fact(history.workflow("approve-release")?)? else {
            anyhow::bail!("missing release approval")
        };
        let complete = history.workflow("complete")?;
        let Event::DeploymentCompleted(done) = lifecycle_fact(complete)? else {
            anyhow::bail!("deployment incomplete")
        };
        let pin = complete.pins.first().context("missing activation receipt")?;
        ensure!(pin.length <= 32768, "oversized activation receipt");
        let route = TargetReceipt::decode(object(store, project, pin).await?.as_slice())?;
        ensure!(
            route.target_id == TARGET
                && route.passed
                && route.phase == "routed"
                && route.suite_digest == target::suite_digest()
                && route.generation == done.generation
                && route.operation == done.operation
                && route.deployment_ref == done.deployment_ref
                && route.artifact_ref == done.health_ref
                && route.evidence_ref == done.routing_ref
                && route.authority_ref == approval.approval_ref
                && route.artifact_ref == approval.artifact_ref
                && approval.candidate_ref == subject
                && accepted.source_ref == subject
                && accepted.patch_ref == patch.patch_ref
                && approval.expires_at == route.expires_at
                && complete.decided_at < approval.expires_at,
            "completion differs from signed approval"
        );
        let source_report = history
            .workflow("source-authorize")?
            .pins
            .first()
            .context("missing source proof")?;
        ensure!(source_report.length <= 8 << 20, "oversized source proof");
        let proof: super::input::Inspection = serde_json::from_slice(&object(store, project, source_report).await?)?;
        ensure!(
            proof.producer == "scheduler-proof" && proof.receipt == accepted.replay_ref,
            "wrong source proof"
        );
        let base = products.revision.context("missing base")?;
        let request = build::Request {
            build_key: BUILD.into(),
            builder_key: trust.builder,
            candidate_digest: candidate.clone(),
            candidate_ref: subject,
            commit: proof.commit.context("missing proved commit")?,
            incarnation: store.incarnation(),
            plan_ref: approval.plan_ref.clone(),
            policy,
            project: project.clone(),
            revision: base.clone(),
            source: proof.receipt,
        };
        let build = attest::build(store, history, &builder, &request, &route).await?;
        Ok(Self {
            publisher,
            route,
            build,
            base,
            candidate,
            position: complete.position,
            completion: digest(&complete.encode_to_vec()),
        })
    }
}
