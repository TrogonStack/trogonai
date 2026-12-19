//! Run CreateSchedule on the reviewed bytes before the native host handles the same wire command.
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
use trogon_verification::{Service, now, target::LocalTarget};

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
