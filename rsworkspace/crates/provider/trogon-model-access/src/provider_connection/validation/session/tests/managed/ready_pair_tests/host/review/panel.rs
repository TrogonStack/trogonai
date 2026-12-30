//! Limit the mounted panel to one signed review. Only the Rust parent holds
//! the administrator's headers. No HTTP listener is exposed on the network.

use std::{ffi::OsString, process::Stdio};

use anyhow::{Result, anyhow, ensure};
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, OriginalUri, State},
    http::{StatusCode, header::CONTENT_TYPE},
    response::IntoResponse,
    routing::post,
};
use buffa::Message;
use tokio::{
    net::UnixListener,
    process::Command,
    sync::{mpsc, oneshot},
    time::{Duration, timeout},
};
use trogon_std::env::{ReadEnv, SystemEnv};
use trogonai_proto::teams::{AnswerSessionInputRequest, GetActivityRequest, GetSessionInputRequest};

use super::super::ACTIVITY;
use super::{ANSWER, GET, Host};

#[derive(Debug, PartialEq, Eq)]
enum Stage {
    Activity,
    Search,
    Open,
    Pending,
    Answered,
    Confirmed,
}

struct Call {
    path: String,
    body: Bytes,
    reply: oneshot::Sender<Vec<u8>>,
}

async fn forward(
    State(tx): State<mpsc::Sender<Call>>,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Result<impl IntoResponse, StatusCode> {
    let (reply, rx) = oneshot::channel();
    tx.send(Call {
        path: uri.path().to_owned(),
        body,
        reply,
    })
    .await
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok((
        [(CONTENT_TYPE, "application/proto")],
        rx.await.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
    ))
}

pub(super) async fn run(host: &Host, socket: OsString, pending: AnswerSessionInputRequest) -> Result<()> {
    let node = SystemEnv
        .var_os("TROGONAI_TEAM_REVIEW_NODE")
        .ok_or_else(|| anyhow!("missing Node"))?;
    let console = SystemEnv
        .var_os("TROGONAI_TEAM_REVIEW_CONSOLE")
        .ok_or_else(|| anyhow!("missing Console"))?;
    let listener = UnixListener::bind(&socket)?;
    let (tx, mut calls) = mpsc::channel(1);
    let app = Router::new()
        .route(ACTIVITY, post(forward))
        .route(GET, post(forward))
        .route(ANSWER, post(forward))
        .layer(DefaultBodyLimit::max(4096))
        .with_state(tx);
    let mut panel = Command::new(node)
        .env_clear()
        .current_dir(console)
        .args([
            "node_modules/vitest/vitest.mjs",
            "run",
            "--config",
            "src/features/teams/acceptance/vitest.registry.config.ts",
        ])
        .env("TROGONAI_TEAM_REVIEW_SOCKET", socket)
        .env("TROGONAI_TEAM_REVIEW_PROJECT", &host.project)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let serve = async {
        let mut stage = Stage::Activity;
        loop {
            let call = tokio::select! {
                status = panel.wait() => {
                    ensure!(status?.success() && stage == Stage::Confirmed, "review panel stopped at {stage:?}");
                    eprintln!("Signed registry review panel confirmed");
                    return Ok(());
                }
                request = calls.recv() => request.ok_or_else(|| anyhow!("panel disconnected"))?,
            };
            let result = match call.path.as_str() {
                ACTIVITY if stage == Stage::Activity => {
                    let request = GetActivityRequest::decode_from_slice(&call.body)?;
                    ensure!(request.project_id == pending.project_id && request.team_id == pending.team_id);
                    ensure!(request.before_handoff_id.is_none());
                    stage = Stage::Search;
                    host.post(ACTIVITY, request, StatusCode::OK).await?
                }
                GET if stage != Stage::Activity => {
                    let request = GetSessionInputRequest::decode_from_slice(&call.body)?;
                    ensure!(request.project_id == pending.project_id && request.team_id == pending.team_id);
                    ensure!(request.handoff_id == pending.handoff_id);
                    stage = match stage {
                        Stage::Search => Stage::Open,
                        Stage::Answered | Stage::Confirmed => Stage::Confirmed,
                        _ => Stage::Pending,
                    };
                    host.post(GET, request, StatusCode::OK).await?
                }
                ANSWER if stage == Stage::Pending => {
                    let request = AnswerSessionInputRequest::decode_from_slice(&call.body)?;
                    ensure!(request == pending, "unexpected review decision");
                    let body = host.confirm_answer(request).await?;
                    stage = Stage::Answered;
                    body
                }
                _ => anyhow::bail!("unexpected review panel request"),
            };
            ensure!(call.reply.send(result).is_ok(), "review panel left before response");
        }
    };
    tokio::select! {
        result = axum::serve(listener, app) => Err(anyhow!("review socket stopped: {result:?}")),
        result = timeout(Duration::from_secs(25), serve) => result?,
    }
}
