use super::{App, Mode, error, schedule::RoutePin, work};
use anyhow::{Result, ensure};
use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use prost::Message;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path, sync::Arc};
use trogon_verification::{
    Journal, Project, Stored,
    delivery::Status,
    lifecycle::LifecycleView,
    now,
    proof::ProofView,
    report::{ReportStore, State as ReportState},
    target::LocalTarget,
    wire::Receipt,
    wire::{
        AuthorizeRoute, Decision, ObjectPin, ProposeClaim, TargetReceipt, decision::Outcome, fact::Value,
        proof_event::Fact,
    },
    workflow::Progress,
};

#[derive(Serialize)]
struct Entry {
    actor: String,
    role: String,
    kind: String,
    key: String,
    at: u64,
    correlation: String,
    cause: String,
    pins: Vec<ObjectPin>,
}

pub(super) struct Cache {
    project: Project,
    repository_report: Option<String>,
    events: Vec<Entry>,
    claims: BTreeMap<String, ProposeClaim>,
}

impl Cache {
    fn replay(key: &str, records: &[Stored]) -> Result<Self> {
        let project = Project::replay(key, records)?;
        let mut repository_report = None;
        let mut events = Vec::with_capacity(records.len());
        let mut claims = BTreeMap::new();
        for stored in records {
            let row = Decision::decode(stored.bytes.as_slice())?;
            if repository_report.is_none() {
                repository_report = work::registration_report(&row);
            }
            if let Some(Outcome::Accepted(accepted)) = row.outcome
                && let Some(Value::Proof(event)) = accepted.value
            {
                let proposal = match event.fact {
                    Some(Fact::ClaimProposed(p)) => Some(p),
                    Some(Fact::ClaimRevised(p)) => p.successor,
                    _ => None,
                };
                if let Some(p) = proposal {
                    claims.insert(row.key.clone(), p);
                }
            }
            events.push(Entry {
                role: row.role,
                actor: row.actor,
                key: row.key,
                kind: row.kind,
                at: row.decided_at,
                correlation: row.correlation,
                cause: row.cause,
                pins: row.pins,
            });
        }
        ensure!(events.len() == project.receipts.len(), "incomplete decision history");
        Ok(Self {
            project,
            repository_report,
            events,
            claims,
        })
    }
}

#[derive(Deserialize)]
struct ReportInput {
    report_incarnation: String,
    schedule_id: String,
    occurrence_sequence: u64,
    view: SavedView,
    comparison: Option<Comparison>,
}

#[derive(Deserialize, Serialize)]
struct Comparison {
    #[serde(default)]
    routed: bool,
    schedule_id: String,
    artifact: String,
    deployment: String,
    generation: u64,
    position: u64,
    event_digest: String,
    command_digest: String,
}

#[derive(Deserialize)]
struct SavedView {
    state: String,
    spec: Option<Spec>,
    due_at: String,
    result_ref: String,
    cleanup_receipt: String,
}

#[derive(Deserialize)]
struct Spec {
    provider: String,
}

#[derive(Serialize)]
struct Report {
    schedule: String,
    sequence: u64,
    provider: String,
    phase: String,
    due: String,
    result: bool,
    cleaned: bool,
    archived: bool,
    comparison: Option<Comparison>,
}

async fn report(app: &App, path: &Path, archived: bool) -> Result<Report> {
    let meta = tokio::fs::symlink_metadata(path).await?;
    ensure!(meta.is_file() && meta.len() <= 256 * 1024, "invalid report");
    let file = tokio::fs::read(path).await?;
    ensure!(file.len() <= 256 * 1024, "oversized report");
    let input: ReportInput = serde_json::from_slice(&file)?;
    let comparison = input.comparison.filter(|c| {
        archived
            && c.routed
            && c.schedule_id == input.schedule_id
            && [&c.event_digest, &c.command_digest, &c.artifact, &c.deployment]
                .iter()
                .all(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
    });
    let view = if archived {
        input.view
    } else {
        let store = ReportStore::resume(
            app.client.clone(),
            &app.project,
            app.replicas,
            &input.report_incarnation,
        )
        .await?;
        let current = store.view(&input.schedule_id, input.occurrence_sequence).await?;
        ensure!(current.state != ReportState::Absent, "missing report");
        SavedView {
            state: serde_json::from_value(serde_json::to_value(current.state)?)?,
            spec: current.spec.map(|s| Spec { provider: s.provider }),
            due_at: current.due_at,
            result_ref: current.result_ref,
            cleanup_receipt: current.cleanup_receipt,
        }
    };
    Ok(Report {
        schedule: input.schedule_id,
        sequence: input.occurrence_sequence,
        phase: view.state,
        provider: view.spec.map_or_else(|| "unassigned".to_owned(), |s| s.provider),
        due: view.due_at,
        result: !view.result_ref.is_empty(),
        cleaned: !view.cleanup_receipt.is_empty(),
        archived,
        comparison,
    })
}

#[derive(Serialize)]
struct DeliverySummary<'a> {
    source: &'a str,
    attempt: u64,
    digest: &'a str,
    status: &'static str,
}

#[derive(Serialize)]
struct Snapshot<'a> {
    project: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    repository_work: Option<&'a work::RepositoryWork>,
    incarnation: String,
    route_expired: bool,
    route_grant: Option<&'a AuthorizeRoute>,
    runtime_status: Option<&'static str>,
    position: u64,
    head: u64,
    policy: &'a str,
    withdrawn: &'a std::collections::BTreeSet<String>,
    proof: ProofView<'a>,
    lifecycle: Vec<LifecycleView<'a>>,
    receipts: &'a [Receipt],
    deliveries: BTreeMap<&'a str, DeliverySummary<'a>>,
    sampled_at: u64,
    events: &'a [Entry],
    claims: &'a BTreeMap<String, ProposeClaim>,
    target: Option<TargetReceipt>,
    target_unavailable: bool,
    reports: Vec<Report>,
    missing_reports: usize,
    mode: &'static str,
    product_mode: &'static str,
    busy: bool,
    progress: Option<&'a Progress>,
}

async fn runtime_status(app: &App, state: &Project, sampled_at: u64) -> Option<&'static str> {
    let directory = app.options.runtime_directory.as_ref()?;
    let ready = app.options.scheduler_ready.as_ref()?;
    let Some(grant) = state.current_route(sampled_at) else {
        return Some(match &state.route {
            Some(r) if r.expires_at <= sampled_at => "expired",
            Some(_) => "blocked",
            None => "awaiting approval",
        });
    };
    let expected = RoutePin::for_grant(app, grant);
    let route = directory.join("route.json");
    let matches = tokio::fs::symlink_metadata(&route)
        .await
        .is_ok_and(|m| m.is_file() && m.len() <= 8192)
        && pin_matches(&route, &expected).await;
    if !matches {
        return Some("awaiting route");
    }
    if !tokio::fs::symlink_metadata(ready)
        .await
        .is_ok_and(|m| m.is_file() && m.len() == 6)
        || !tokio::fs::read(ready).await.is_ok_and(|b| b == b"ready\n")
        || !std::fs::File::open(ready)
            .is_ok_and(|file| matches!(file.try_lock_shared(), Err(std::fs::TryLockError::WouldBlock)))
    {
        return Some("awaiting scheduler");
    }
    if !app
        .store
        .project_head(&app.project)
        .await
        .is_ok_and(|head| head == state.head)
        || !now().is_ok_and(|t| t < grant.expires_at)
    {
        return Some("stale");
    }
    Some("ready")
}

#[derive(Deserialize)]
struct RuntimeRoute {
    pin: RoutePin,
}

async fn pin_matches(path: &Path, expected: &RoutePin) -> bool {
    let Ok(bytes) = tokio::fs::read(path).await else {
        return false;
    };
    serde_json::from_slice::<RuntimeRoute>(&bytes).is_ok_and(|route| &route.pin == expected)
}

async fn read(app: &App) -> Result<Response> {
    let mut cache = app.cache.lock().await;
    let head = app.store.project_head(&app.project).await?;
    if cache.as_ref().is_none_or(|c| c.project.head != head) {
        let records = app.store.read(&app.project).await?;
        *cache = Some(Cache::replay(&app.project, &records)?);
    }
    let Some(view) = cache.as_ref() else {
        anyhow::bail!("missing project")
    };
    let mut reports = Vec::new();
    let mut missing_reports = 0;
    for (files, archived) in [
        (&app.options.report_receipt, false),
        (&app.options.report_archive, true),
    ] {
        for file in files {
            match report(app, file, archived).await {
                Ok(observation) => reports.push(observation),
                Err(_) => missing_reports += 1,
            }
        }
    }
    let (mode, target) = match &app.options.mode {
        None => (
            "observe",
            match &app.options.test_archive {
                Some(root) => LocalTarget::open(root, "scheduler").and_then(|t| t.readback()),
                None => Ok(None),
            },
        ),
        Some(Mode::Operate(config)) => {
            let target = if config.root.join("scheduler").exists() {
                LocalTarget::open(&config.root, "scheduler").and_then(|t| t.readback())
            } else if view.project.lifecycle.view().iter().any(|row| row.kind == "deployment") {
                Err(anyhow::anyhow!("missing target history"))
            } else {
                Ok(None)
            };
            ("operator", target)
        }
    };
    let progress = app.progress.try_lock().ok();
    let inspection = super::super::inspect(&app.project, &view.project)?;
    let deliveries = inspection
        .deliveries
        .iter()
        .map(|(key, delivery)| {
            let status = match &delivery.status {
                Status::Pending => "pending",
                Status::Started { .. } => "started",
                Status::Settled { .. } => "settled",
                Status::Uncertain => "uncertain",
            };
            (
                key.as_str(),
                DeliverySummary {
                    source: &delivery.source,
                    attempt: delivery.attempt,
                    digest: &delivery.digest,
                    status,
                },
            )
        })
        .collect();
    let sampled_at = now()?;
    let snapshot = Snapshot {
        project: inspection.project,
        repository_work: app.options.repository_work.as_ref().filter(|work| {
            app.options.mode.is_none()
                && app.options.runtime_directory.is_none()
                && app.options.test_archive.is_none()
                && work.matches(inspection.project, view.repository_report.as_deref(), &view.claims)
        }),
        incarnation: app.store.incarnation(),
        route_grant: view.project.route.as_ref(),
        runtime_status: runtime_status(app, &view.project, sampled_at).await,
        route_expired: matches!(&target, Ok(Some(t)) if t.phase == "routed" && t.expires_at <= sampled_at),
        position: inspection.position,
        head: inspection.head,
        policy: inspection.policy,
        withdrawn: inspection.withdrawn,
        proof: inspection.proof,
        lifecycle: inspection.lifecycle,
        receipts: inspection.receipts,
        deliveries,
        sampled_at,
        events: &view.events,
        claims: &view.claims,
        reports,
        missing_reports,
        mode,
        product_mode: match &app.options.mode {
            Some(Mode::Operate(_)) => "Atlas · Board · local Harness · signed reviews",
            None if app.options.test_archive.is_some() => "Signed integration test · disposable identities",
            None => "Journal readback",
        },
        busy: progress.is_none(),
        progress: progress.as_deref().and_then(|p| p.as_ref()),
        target_unavailable: target.is_err(),
        target: target.ok().flatten(),
    };
    Ok(Json(snapshot).into_response())
}

pub(super) async fn snapshot(State(app): State<Arc<App>>) -> Response {
    read(&app).await.unwrap_or_else(|_| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Cannot verify the project history. Reconnect the original journal before continuing.",
        )
    })
}

#[cfg(test)]
mod tests;
