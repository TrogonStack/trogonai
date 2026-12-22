//! Loopback-only projection and operator-controlled Scheduler review desk.
mod diagnostics;
mod projection;
mod schedule;
mod work;

use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use std::{net::Ipv4Addr, path::PathBuf, sync::Arc};
use tokio::{net::TcpListener, sync::Mutex};
use trogon_verification::{jetstream::JetStreamJournal, workflow};

#[derive(Args)]
pub(super) struct Options {
    /// Dashboard port on 127.0.0.1.
    #[arg(long, default_value_t = 9148)]
    port: u16,
    /// Advisory requirement counts for the submitted Git report.
    #[arg(long, value_name = "JSON", value_parser = work::parse)]
    repository_work: Option<work::RepositoryWork>,
    /// Observe the verifier sidecar's mounted route.
    #[arg(long, requires = "scheduler_ready", conflicts_with = "test_archive")]
    runtime_directory: Option<PathBuf>,
    /// Observe the Scheduler readiness marker in the same pod.
    #[arg(long, requires = "runtime_directory")]
    scheduler_ready: Option<PathBuf>,
    /// Read a previously saved report-live result and verify its occurrence in the report journal.
    #[arg(long)]
    report_receipt: Vec<PathBuf>,
    /// Display a saved provider result separately from live readback.
    #[arg(long)]
    report_archive: Vec<PathBuf>,
    /// Inspect a stopped signed integration test. Never authorize new operations from an archive.
    #[arg(long)]
    test_archive: Option<PathBuf>,
    #[command(subcommand)]
    mode: Option<Mode>,
}

#[derive(Subcommand)]
enum Mode {
    /// Reconcile one Scheduler workflow with signed reviews and a signed build.
    Operate(SignedRelease),
}

#[derive(Args)]
struct SignedRelease {
    /// Private local target directory.
    #[arg(long)]
    root: PathBuf,
    /// Trusted keys, signed product inputs and build output.
    #[arg(long)]
    release_dir: PathBuf,
    /// Committed Scheduler candidate checkout.
    #[arg(long)]
    checkout: PathBuf,
    /// Producer evidence directory.
    #[arg(long, default_value = ".trogonai/verification/evidence")]
    evidence: PathBuf,
    /// Scheduler design receipt digest.
    #[arg(long)]
    design: String,
    /// Atlas, Board and Harness run directory.
    #[arg(long)]
    products: PathBuf,
    /// Independent reviewer authorized on a separate broker grant.
    #[arg(long)]
    reviewer: String,
}

impl SignedRelease {
    fn workflow(&self) -> workflow::Options {
        workflow::Options {
            root: self.root.clone(),
            release_dir: Some(self.release_dir.clone()),
            checkout: Some(self.checkout.clone()),
            evidence: self.evidence.clone(),
            design: self.design.clone(),
            products: Some(self.products.clone()),
            reviewer: Some(self.reviewer.clone()),
            component: None,
            source: None,
            rehearsal: false,
            incident: false,
            approve: None,
        }
    }
}

struct App {
    store: JetStreamJournal,
    project: String,
    client: async_nats::Client,
    replicas: usize,
    options: Options,
    cache: Mutex<Option<projection::Cache>>,
    diagnostics: Mutex<()>,
    progress: Mutex<Option<workflow::Progress>>,
}

#[derive(Serialize)]
struct Failure {
    message: &'static str,
}

fn error(status: StatusCode, message: &'static str) -> Response {
    (status, Json(Failure { message })).into_response()
}

async fn protect(port: u16, req: Request, next: Next) -> Response {
    let headers = req.headers();
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}") {
        return StatusCode::FORBIDDEN.into_response();
    }
    if req.method() == axum::http::Method::POST
        && (headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(format!("http://{host}").as_str())
            || !headers.get("x-verification-action").is_some_and(|v| v == "review"))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut res = next.run(req).await;
    let headers = res.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(
        "default-src 'none'; style-src 'self'; img-src 'self'; script-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
    ));
    res
}

pub(super) async fn serve(
    client: async_nats::Client,
    store: JetStreamJournal,
    project: &str,
    replicas: usize,
    options: Options,
) -> Result<()> {
    ensure!(
        project != "rehearsal" && !project.starts_with("rehearsal-"),
        "fixture projects cannot be opened in the dashboard"
    );
    ensure!(
        (options.runtime_directory.is_none() || options.mode.is_none())
            && options.port > 0
            && options.report_receipt.len() + options.report_archive.len() <= 32,
        "invalid dashboard options"
    );
    if let Some(path) = &options.test_archive {
        ensure!(
            project == "signed-test" && options.mode.is_none() && path.join("scheduler").is_dir(),
            "expected the read-only test project and its retained target"
        );
    }
    let port = options.port;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    let state = Arc::new(App {
        client,
        store,
        project: project.into(),
        replicas,
        options,
        cache: Mutex::new(None),
        diagnostics: Mutex::new(()),
        progress: Mutex::new(None),
    });
    let router = Router::new()
        .route("/", get(async || Html(include_str!("../web/index.html"))))
        .route(
            "/app.js",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../web/app.js"),
                )
            }),
        )
        .route(
            "/style.css",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../web/style.css"),
                )
            }),
        )
        .route(
            "/mark.png",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "image/png")],
                    include_bytes!("../../../../../brand/logo@500x500.png").as_slice(),
                )
            }),
        )
        .route("/api/project", get(projection::snapshot))
        .route("/api/evidence", get(diagnostics::read))
        .route("/api/scheduler/route", post(schedule::route))
        .route("/api/action", post(action))
        .layer(DefaultBodyLimit::max(2048))
        .layer(middleware::from_fn(move |req, next| protect(port, req, next)))
        .with_state(state);
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Intent {
    Resume,
    #[serde(other)]
    Unsupported,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Action {
    project: String,
    incarnation: String,
    intent: Intent,
    stage: String,
    position: u64,
}

async fn action(State(app): State<Arc<App>>, Json(input): Json<Action>) -> Response {
    // A disconnected browser must not cancel an in-flight provider effect.
    match tokio::spawn(advance(app, input)).await {
        Ok(result) => result,
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Action interrupted. Reconcile the journal before continuing.",
        ),
    }
}

async fn advance(app: Arc<App>, input: Action) -> Response {
    let Some(Mode::Operate(config)) = &app.options.mode else {
        return error(StatusCode::FORBIDDEN, "This dashboard is read-only.");
    };
    if !matches!(input.intent, Intent::Resume) {
        return error(StatusCode::FORBIDDEN, "Only workflow reconciliation is available.");
    }
    let Ok(mut progress) = app.progress.try_lock() else {
        return error(StatusCode::CONFLICT, "Another operation is in progress.");
    };
    let Ok(project) = trogon_verification::Service::new(app.store.clone())
        .load(&app.project)
        .await
    else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Cannot verify the journal. No action was taken.",
        );
    };
    let stage = progress.as_ref().map_or("", |p| p.stage.as_str());
    if input.project != app.project
        || input.incarnation != app.store.incarnation()
        || input.position != project.position
        || input.stage != stage
    {
        return error(
            StatusCode::CONFLICT,
            "This project has changed. Refresh and review the current decision.",
        );
    }
    match workflow::run(&app.store, &app.project, &config.workflow()).await {
        Ok(result) => {
            *progress = Some(result);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(_) => {
            *progress = None;
            error(
                StatusCode::CONFLICT,
                "Workflow stopped. Inspect the latest decision and verify evidence, product receipts and target readback before resuming.",
            )
        }
    }
}
