//! Fence the live Scheduler route and keep the rehearsal comparison isolated.
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use prost::Message;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use trogon_decider_test::conformance::initial_event;
use trogon_verification::{
    Journal, Project, Repository, Service, now,
    target::LocalTarget,
    wire::{AuthorizeRoute, Decision, TargetReceipt, decision::Outcome, fact::Value, lifecycle_event::Fact},
};

use super::{App, Mode, error};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Input {
    project: String,
    incarnation: String,
    schedule_id: String,
    command: String,
}

#[derive(Serialize)]
struct Output {
    artifact: String,
    deployment: String,
    generation: u64,
    position: u64,
    schedule_id: String,
    command_digest: String,
    event_digest: String,
}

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
        !config.rehearsal && config.release_dir.is_some(),
        "verified release required"
    );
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

async fn compare(app: &App, input: Input) -> Result<Output> {
    let Some(Mode::Operate(config)) = &app.options.mode else {
        anyhow::bail!("operator required")
    };
    ensure!(config.rehearsal, "rehearsal only");
    ensure!(
        input.project == app.project && input.incarnation == app.store.incarnation(),
        "different project or journal"
    );
    let progress = app.progress.try_lock()?;
    let step = progress.as_ref().context("resume first")?;
    let project = Service::new(app.store.clone()).load(&app.project).await?;
    ensure!(
        step.stage == "complete" && step.position == project.position,
        "review the current release"
    );
    eligible(&project)?;
    ensure!(
        input.schedule_id.len() == 32 && input.schedule_id.bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid schedule"
    );
    let target = LocalTarget::open(&config.root, "scheduler")?;
    let route = target.readback()?.context("missing route")?;
    let pin = hex::encode(Sha256::digest(route.encode_to_vec()));
    ensure!(
        route.phase == "routed" && route.expires_at > now()? && project.pins.values().any(|p| p.digest == pin),
        "unverified route"
    );
    let component = target.routed_bytes()?;
    ensure!(
        hex::encode(Sha256::digest(&component)) == route.artifact_ref,
        "route changed"
    );
    let command = STANDARD.decode(input.command)?;
    let command_digest = hex::encode(Sha256::digest(&command));
    let schedule_id = input.schedule_id.clone();
    let event = tokio::task::spawn_blocking(move || {
        initial_event(
            &component,
            "type.googleapis.com/trogonai.scheduler.schedules.v1.CreateSchedule",
            &command,
            &schedule_id,
            "trogonai.scheduler.schedules.v1.ScheduleCreated",
        )
    })
    .await??;
    ensure!(
        app.store.project_head(&app.project).await? == project.head
            && target.readback()?.as_ref() == Some(&route)
            && route.expires_at > now()?,
        "release changed"
    );
    Ok(Output {
        artifact: route.artifact_ref,
        deployment: route.deployment_ref,
        generation: route.generation,
        position: project.position,
        schedule_id: input.schedule_id,
        command_digest,
        event_digest: hex::encode(Sha256::digest(&event)),
    })
}

pub(super) async fn decide(State(app): State<Arc<App>>, Json(input): Json<Input>) -> Response {
    match compare(&app, input).await {
        Ok(result) => Json(result).into_response(),
        Err(_) => error(
            StatusCode::CONFLICT,
            "The reviewed route did not accept this schedule. Check deployment, inputs and holds.",
        ),
    }
}
