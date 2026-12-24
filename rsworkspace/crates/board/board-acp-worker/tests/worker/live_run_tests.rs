use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{extract::Request, http::StatusCode, middleware::Next, response::IntoResponse};
use board_acp_worker::{PermissionPolicy, Turn, run_one};
use board_client::tasks::{self, HeldTask, RunTarget};
use board_client::trogonai::board::v1alpha1 as api;
use board_client::trogonai::board::v1alpha1::change_task_request::Action;
use buffa::Message;
use connectrpc::{ConnectError, ErrorCode};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{BoardFixture, Seen, WAIT, board, board_with_router, ready_task, settings, thread, with_agent};

async fn claim(fixture: &BoardFixture) -> HeldTask {
    let id = ready_task(fixture, "Report changes to this task").await;
    let (task, _) = tasks::claim_task(&fixture.client, &fixture.board, RunTarget::Task(id), 60_000, "report")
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

#[derive(Clone, Copy)]
enum WriteFault {
    Unavailable,
    Stall,
    StallThenDeny,
}

async fn intercept_first_write(fault: WriteFault) -> (BoardFixture, oneshot::Receiver<api::ChangeTaskRequest>) {
    let (sender, first) = oneshot::channel();
    let sender = Arc::new(Mutex::new(Some(sender)));
    let deny_retry = Arc::new(AtomicBool::new(matches!(fault, WriteFault::StallThenDeny)));
    let fixture = Box::pin(board_with_router(|router| {
        router.layer(axum::middleware::from_fn(move |request: Request, next: Next| {
            let sender = sender.clone();
            let deny_retry = deny_retry.clone();
            async move {
                if !request.uri().path().ends_with("/ChangeTask") {
                    return next.run(request).await;
                }
                let (parts, body) = request.into_parts();
                let bytes = axum::body::to_bytes(body, 1024 * 1024).await.unwrap();
                let command = api::ChangeTaskRequest::decode(&mut bytes.as_ref()).unwrap();
                if matches!(
                    &command.action,
                    Some(Action::RecordLiveRun(_) | Action::ClearLiveRun(_))
                ) {
                    let held = sender.lock().unwrap().take();
                    if let Some(held) = held {
                        held.send(command).unwrap();
                        if !matches!(fault, WriteFault::Unavailable) {
                            std::future::pending::<()>().await;
                        }
                        return StatusCode::SERVICE_UNAVAILABLE.into_response();
                    }
                    if deny_retry.swap(false, Ordering::SeqCst) {
                        return StatusCode::FORBIDDEN.into_response();
                    }
                }
                next.run(Request::from_parts(parts, bytes.into())).await
            }
        }))
    }))
    .await;
    (fixture, first)
}

async fn time_out_write(
    first: impl Future<Output = anyhow::Result<()>>,
    held: oneshot::Receiver<api::ChangeTaskRequest>,
) -> api::ChangeTaskRequest {
    tokio::pin!(first);
    let held = tokio::select! {
        result = &mut first => panic!("write was not held: {result:?}"),
        request = tokio::time::timeout(WAIT, held) => request.unwrap().unwrap(),
    };
    assert!(tokio::time::timeout(Duration::from_millis(20), first).await.is_err());
    held
}

#[tokio::test]
async fn delayed_report_after_timeout_cannot_replace_a_newer_snapshot() {
    let (fixture, held) = intercept_first_write(WriteFault::Stall).await;
    let task = claim(&fixture).await;
    let old = time_out_write(report(&fixture, &task, "first"), held).await;
    report(&fixture, &task, "second").await.unwrap();
    fixture.client.change_task(old).await.unwrap();
    assert_eq!(thread(&fixture, &task.id).await.task.live_run.terminal, "second");
}

#[tokio::test]
async fn receipt_for_empty_clear_prevents_a_late_clear_from_removing_a_new_report() {
    let (fixture, held) = intercept_first_write(WriteFault::Stall).await;
    let task = claim(&fixture).await;
    let clear = tasks::clear_live_run(&fixture.client, &fixture.board, &task, "session");
    let old = time_out_write(clear, held).await;
    report(&fixture, &task, "new").await.unwrap();
    fixture.client.change_task(old).await.unwrap();
    assert_eq!(thread(&fixture, &task.id).await.task.live_run.terminal, "new");
}

#[tokio::test]
async fn receipt_for_identical_report_prevents_a_late_report_from_replacing_a_newer_one() {
    let (fixture, held) = intercept_first_write(WriteFault::Stall).await;
    let task = claim(&fixture).await;
    let old = time_out_write(report(&fixture, &task, "first"), held).await;
    let mut duplicate = old.clone();
    duplicate.idempotency_key = Some("another-report".into());
    fixture.client.change_task(duplicate).await.unwrap();
    report(&fixture, &task, "second").await.unwrap();
    fixture.client.change_task(old).await.unwrap();
    assert_eq!(thread(&fixture, &task.id).await.task.live_run.terminal, "second");
}

#[tokio::test]
async fn receipt_still_required_after_a_denied_retry_of_an_uncertain_report() {
    let (fixture, held) = intercept_first_write(WriteFault::StallThenDeny).await;
    let task = claim(&fixture).await;
    let old = time_out_write(report(&fixture, &task, "first"), held).await;
    let denied = report(&fixture, &task, "second").await.unwrap_err();
    assert_eq!(
        denied.downcast_ref::<ConnectError>().unwrap().code,
        ErrorCode::PermissionDenied
    );
    assert!(thread(&fixture, &task.id).await.task.live_run.as_option().is_none());
    report(&fixture, &task, "second").await.unwrap();
    fixture.client.change_task(old).await.unwrap();
    assert_eq!(thread(&fixture, &task.id).await.task.live_run.terminal, "second");
}

#[tokio::test]
async fn quiet_turn_retries_a_failed_report_without_another_agent_update() {
    let (fixture, first) = intercept_first_write(WriteFault::Unavailable).await;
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
