//! Fence the signed Scheduler route against the latest journal and target.
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use axum::{Json, extract::State, http::StatusCode};
use prost::Message;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use trogon_verification::{
    Journal, Project, Repository, now,
    target::LocalTarget,
    wire::{AuthorizeRoute, Decision, TargetReceipt, decision::Outcome, fact::Value, lifecycle_event::Fact},
};

use super::{App, Mode};

fn eligible(project: &Project) -> Result<()> {
    ensure!(
        project.withdrawn.is_empty() && project.lifecycle.view().iter().all(|row| !row.held),
        "release restricted"
    );
    for key in ["design-proof", "source-proof"] {
        ensure!(
            project.published(key, project.proofs.manifest(key).context("missing manifest")?),
            "claim restricted"
        );
    }
    Ok(())
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct RoutePin {
    project: String,
    incarnation: String,
    position: u64,
    generation: u64,
    artifact: String,
    deployment: String,
    expires_at: u64,
}

impl RoutePin {
    pub(super) fn for_grant(app: &App, grant: &AuthorizeRoute) -> Self {
        Self {
            project: app.project.clone(),
            incarnation: app.store.incarnation(),
            position: grant.release_position,
            generation: grant.generation,
            deployment: grant.deployment.clone(),
            artifact: grant.artifact.clone(),
            expires_at: grant.expires_at,
        }
    }

    fn matches(&self, receipt: &TargetReceipt) -> bool {
        receipt.target_id == "scheduler"
            && receipt.phase == "routed"
            && receipt.passed
            && receipt.generation == self.generation
            && receipt.artifact_ref == self.artifact
            && receipt.deployment_ref == self.deployment
            && receipt.expires_at == self.expires_at
    }
}

async fn authorize(app: &App, pin: RoutePin) -> Result<()> {
    let Some(Mode::Operate(config)) = &app.options.mode else {
        anyhow::bail!("operator required")
    };
    ensure!(
        app.project == pin.project && app.store.incarnation() == pin.incarnation,
        "wrong journal"
    );
    let progress = app.progress.lock().await;
    let step = progress.as_ref().context("resume release first")?;
    ensure!(
        step.stage == "complete" && step.position == pin.position,
        "stale release"
    );
    let records = app.store.read(&app.project).await?;
    let project = Project::replay(&app.project, &records)?;
    eligible(&project)?;
    ensure!(
        project.position == pin.position
            && project.lifecycle.view().iter().any(|row| row.kind == "deployment"
                && row.key == "scheduler"
                && row.phase == "serving"
                && row.generation == Some(pin.generation)),
        "no current deployment"
    );
    let last = Decision::decode(records.last().context("missing completion")?.bytes.as_slice())?;
    ensure!(
        last.id == "wf-complete" && last.key == "scheduler",
        "unexpected final decision"
    );
    let Some(Outcome::Accepted(fact)) = last.outcome else {
        anyhow::bail!("completion was refused")
    };
    let Some(Value::Lifecycle(event)) = fact.value else {
        anyhow::bail!("missing deployment")
    };
    let Some(Fact::DeploymentCompleted(completed)) = event.fact else {
        anyhow::bail!("deployment incomplete")
    };
    ensure!(config.root.join("scheduler").is_dir(), "missing target");
    let target = LocalTarget::open(&config.root, "scheduler")?;
    let receipt = target.readback()?.context("missing activation")?;
    let digest = hex::encode(Sha256::digest(receipt.encode_to_vec()));
    ensure!(
        pin.matches(&receipt)
            && completed.generation == receipt.generation
            && completed.deployment_ref == receipt.deployment_ref
            && completed.routing_ref == receipt.evidence_ref
            && completed.operation == receipt.operation
            && completed.health_ref == receipt.artifact_ref
            && last.pins.iter().any(|p| p.digest == digest),
        "route differs from completion"
    );
    for expected in [&digest, &pin.artifact] {
        let object = project
            .pins
            .values()
            .find(|p| &p.digest == expected)
            .context("missing evidence")?;
        app.store.verify_pin(&app.project, object).await?;
    }
    ensure!(
        app.store.project_head(&app.project).await? == project.head
            && target.readback()?.as_ref() == Some(&receipt)
            && receipt.expires_at > now()?,
        "route changed"
    );
    Ok(())
}

pub(super) async fn route(State(app): State<Arc<App>>, Json(pin): Json<RoutePin>) -> StatusCode {
    match authorize(&app, pin).await {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(_) => StatusCode::CONFLICT,
    }
}
