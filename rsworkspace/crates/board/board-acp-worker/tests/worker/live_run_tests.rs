use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{extract::Request, http::StatusCode, middleware::Next, response::IntoResponse};
use board_acp_worker::{PermissionPolicy, Turn, run_one};
use board_client::tasks::{self, HeldTask, RunTarget};
use board_client::trogonai::board::v1 as api;
use buffa::Message;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{BoardFixture, Seen, WAIT, board, board_with_router, ready_task, settings, thread, with_agent};

async fn claim(fixture: &BoardFixture) -> HeldTask {
    let id = ready_task(fixture, "Report changes to this task").await;
    let (task, _) = tasks::claim_task(&fixture.client, &fixture.board, RunTarget::Thread(id), 60_000, "report")
        .await
        .unwrap()
        .unwrap();
    tasks::record_session(&fixture.client, &fixture.board, &task, "session")
        .await
        .unwrap();
    task
}

async fn report(fixture: &BoardFixture, task: &HeldTask, terminal: &str) -> anyhow::Result<()> {
    let run = api::TaskLiveRun {
        checkout: "/workspace".into(),
        agent: "test".into(),
        liveness: "running".into(),
        terminal: terminal.into(),
        ..Default::default()
    };
    tasks::record_live_run(&fixture.client, &fixture.board, task, "session", run).await
}

#[tokio::test]
async fn identical_snapshots_replay_but_a_return_to_an_earlier_value_is_a_new_write() {
    let fixture = board().await;
    let task = claim(&fixture).await;
    for terminal in ["first", "first", "second", "first"] {
        let result = report(&fixture, &task, terminal).await;
        assert!(result.is_ok(), "failed to report {terminal}: {result:?}");
        let state = thread(&fixture, &task.id).await;
        assert_eq!(state.task.live_run.terminal, terminal);
    }
    tasks::clear_live_run(&fixture.client, &fixture.board, &task, "session")
        .await
        .unwrap();
    report(&fixture, &task, "first").await.unwrap();
    assert_eq!(thread(&fixture, &task.id).await.task.live_run.terminal, "first");
}

#[tokio::test]
async fn a_rejected_report_does_not_block_a_corrected_snapshot() {
    let fixture = board().await;
    let task = claim(&fixture).await;
    let error = tasks::record_live_run(
        &fixture.client,
        &fixture.board,
        &task,
        "session",
        api::TaskLiveRun::default(),
    )
    .await
    .unwrap_err();
    assert!(!tasks::retry_live_run_write(&error));
    report(&fixture, &task, "corrected").await.unwrap();
    assert_eq!(thread(&fixture, &task.id).await.task.live_run.terminal, "corrected");
}

async fn intercept_first_report(stall: bool) -> (BoardFixture, oneshot::Receiver<api::ChangeTaskRequest>) {
    let (sender, first) = oneshot::channel();
    let sender = Arc::new(Mutex::new(Some(sender)));
    let fixture = Box::pin(board_with_router(|router| {
        router.layer(axum::middleware::from_fn(move |request: Request, next: Next| {
            let sender = sender.clone();
            async move {
                if !request.uri().path().ends_with("/ChangeTask") {
                    return next.run(request).await;
                }
                let (parts, body) = request.into_parts();
                let bytes = axum::body::to_bytes(body, 1024 * 1024).await.unwrap();
                let command = api::ChangeTaskRequest::decode(&mut bytes.as_ref()).unwrap();
                if matches!(
                    &command.action,
                    Some(api::change_task_request::Action::RecordLiveRun(_))
                ) {
                    let held = sender.lock().unwrap().take();
                    if let Some(held) = held {
                        held.send(command).unwrap();
                        if stall {
                            std::future::pending::<()>().await;
                        }
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                }
                next.run(Request::from_parts(parts, bytes.into())).await
            }
        }))
    }))
    .await;
    (fixture, first)
}

#[tokio::test]
async fn delayed_report_after_timeout_cannot_replace_a_newer_snapshot() {
    let (fixture, held) = intercept_first_report(true).await;
    let task = claim(&fixture).await;
    let old = {
        let first = report(&fixture, &task, "first");
        tokio::pin!(first);
        let held = tokio::select! {
            result = &mut first => panic!("report was not held: {result:?}"),
            request = tokio::time::timeout(WAIT, held) => request.unwrap().unwrap(),
        };
        assert!(tokio::time::timeout(Duration::from_millis(20), first).await.is_err());
        held
    };
    report(&fixture, &task, "second").await.unwrap();
    fixture.client.change_task(old).await.unwrap();
    assert_eq!(thread(&fixture, &task.id).await.task.live_run.terminal, "second");
}

#[tokio::test]
async fn quiet_turn_retries_a_failed_report_without_another_agent_update() {
    let (fixture, first) = intercept_first_report(false).await;
    let id = ready_task(&fixture, "hang forever").await;
    with_agent(Arc::new(Seen::default()), PermissionPolicy::Deny, |bridge, client| {
        Box::pin(async move {
            let stop = CancellationToken::new();
            let settings = settings(&fixture, Duration::from_secs(60));
            let worker = run_one(&fixture.client, bridge.as_ref(), &client, &settings, &stop);
            tokio::pin!(worker);
            let retry = async {
                tokio::time::timeout(WAIT, first).await.unwrap().unwrap();
                let recorded = tokio::time::timeout(WAIT / 2, async {
                    while thread(&fixture, &id).await.task.live_run.as_option().is_none() {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                })
                .await;
                assert!(
                    recorded.is_ok(),
                    "no retry after the gateway rejected a quiet turn's first report"
                );
            };
            tokio::select! {
                result = &mut worker => panic!("quiet turn ended before retry: {result:?}"),
                () = retry => stop.cancel(),
            }
            assert_eq!(
                tokio::time::timeout(WAIT, worker).await.unwrap().unwrap(),
                Turn::Stopped
            );
        })
    })
    .await;
}
