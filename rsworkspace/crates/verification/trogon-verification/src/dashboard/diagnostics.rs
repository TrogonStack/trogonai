//! Read-only, operator-scoped diagnostics. Never starts a producer or accepts a path from HTTP.
use std::{path::Path, sync::Arc, time::Duration};

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use tokio::{process::Command, time::timeout};

use super::{App, Mode, error};

pub(super) async fn read(State(app): State<Arc<App>>) -> Response {
    let Some(Mode::Operate(options)) = &app.options.mode else {
        return error(StatusCode::FORBIDDEN, "No evidence directory configured.");
    };
    let Ok(_guard) = app.diagnostics.try_lock() else {
        return error(StatusCode::TOO_MANY_REQUESTS, "Inspection in progress.");
    };
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../projects/verification-platform/diagnostics.py");
    let mut command = Command::new("python3");
    command
        .kill_on_drop(true)
        .arg("-B")
        .arg(script)
        .arg("--store")
        .arg(&options.evidence)
        .arg("--json");
    if let Ok(Ok(output)) = timeout(Duration::from_secs(10), command.output()).await
        && output.status.success()
        && output.stdout.len() <= 1024 * 1024
        && let Ok(data) = serde_json::from_slice::<serde_json::Value>(&output.stdout)
        && data["schema"] == 1
        && data["advisory"] == true
        && data["producers"].is_array()
    {
        return Json(data).into_response();
    }
    error(StatusCode::SERVICE_UNAVAILABLE, "Unable to inspect the local evidence.")
}
