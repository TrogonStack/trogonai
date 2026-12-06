//! The `status-hook` behavior: report to the granted pane, and hand any
//! refusal back as a handler error so a test sees what the guest was told.

use serde::Serialize;

use crate::bindings::trogonstack::trogonai_hook::multiplexer;
use crate::bindings::trogonstack::trogonai_hook::types::{AttentionKind, HandlerError, Invocation, PostTurnEndInput};
use crate::constants::OVERSIZED_LINE_BYTES;

#[derive(Serialize)]
struct PaneReport<'a> {
    id: &'a str,
    method: &'a str,
    params: PaneReportParams<'a>,
}

#[derive(Serialize)]
struct PaneReportParams<'a> {
    pane_id: &'a str,
    source: &'a str,
    agent: &'a str,
    state: &'a str,
}

#[derive(Serialize)]
struct LifecycleReport<'a> {
    event: &'a str,
    session: &'a Option<String>,
    turn: Option<u64>,
    resumable: Option<bool>,
}

pub(crate) async fn post_turn_end(_input: PostTurnEndInput) -> Result<(), HandlerError> {
    let pane = multiplexer::pane().ok_or_else(|| HandlerError::Failed("NoPane".to_owned()))?;
    let line = serde_json::to_string(&PaneReport {
        id: "1",
        method: "pane.report_agent",
        params: PaneReportParams {
            pane_id: &pane,
            source: "custom:trogonai",
            agent: "trogonai",
            state: "idle",
        },
    })
    .map_err(|error| HandlerError::Failed(error.to_string()))?;
    send(line).await
}

/// Sends lines the host must refuse: one that would smuggle a second
/// request, and one over the size limit.
pub(crate) async fn attention_required(kind: AttentionKind) -> Result<(), HandlerError> {
    let line = if kind == AttentionKind::Permission {
        "{\"id\":\"1\"}\n{\"id\":\"2\"}".to_owned()
    } else {
        "x".repeat(OVERSIZED_LINE_BYTES)
    };
    send(line).await
}

/// Names the event, the session it belongs to, and the turn, so a test
/// can check each reached the guest with what it carries.
pub(crate) async fn lifecycle(
    event: &str,
    invocation: &Invocation,
    resumable: Option<bool>,
) -> Result<(), HandlerError> {
    let line = serde_json::to_string(&LifecycleReport {
        event,
        session: &invocation.scope.session,
        turn: invocation.turn,
        resumable,
    })
    .map_err(|error| HandlerError::Failed(error.to_string()))?;
    send(line).await
}

async fn send(line: String) -> Result<(), HandlerError> {
    multiplexer::send(line)
        .await
        .map_err(|error| HandlerError::Failed(format!("{error:?}")))
}
