use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol::v1::schema::{PermissionOption, PermissionOptionKind};
use axum::{extract::Request, middleware::Next, response::IntoResponse};
use board_acp_worker::{BoardPermissionResponder, PermissionError, PermissionIdentity, PermissionResponder};
use board_client::tasks::{self, RunTarget};
use board_client::trogonai::board::v1alpha1::{ChangeTaskRequest, change_task_request::Action};
use buffa::Message;
use tokio::sync::Notify;

use super::support::{BoardFixture, board_with_router, ready_task, thread};
use super::{WAIT, approve, pending_permission};

#[derive(Clone, Copy)]
enum Fault {
    None,
    StallSubmission,
    HoldFirstSubmission,
    LoseReplayReply,
    RejectAllAttempts,
    StallRead,
    HoldClear,
    RejectFirstClear,
    LoseSubmissionReplyAndRejectFirstClear,
}

#[derive(Default)]
struct Gate {
    stalled: Notify,
    resume: Notify,
    delayed: Mutex<Option<ChangeTaskRequest>>,
    replay_accepted: AtomicBool,
}

async fn intercept(
    request: Request,
    next: Next,
    fault: Fault,
    gate: &Gate,
    armed: &AtomicBool,
) -> axum::response::Response {
    let unavailable = axum::http::StatusCode::SERVICE_UNAVAILABLE;
    let (request, action) = if request.uri().path().ends_with("/ChangeTask") {
        let (parts, body) = request.into_parts();
        let bytes = axum::body::to_bytes(body, 1024 * 1024).await.unwrap();
        let command = ChangeTaskRequest::decode(&mut bytes.as_ref()).unwrap();
        if matches!(fault, Fault::HoldFirstSubmission)
            && matches!(&command.action, Some(Action::RequestPermission(_)))
            && armed.swap(false, Ordering::SeqCst)
        {
            *gate.delayed.lock().unwrap() = Some(command);
            gate.stalled.notify_one();
            return std::future::pending().await;
        }
        (Request::from_parts(parts, bytes.into()), command.action)
    } else {
        (request, None)
    };
    if matches!(
        fault,
        Fault::RejectFirstClear | Fault::LoseSubmissionReplyAndRejectFirstClear
    ) && matches!(action, Some(Action::ClearPermission(_)))
        && armed.swap(false, Ordering::SeqCst)
    {
        return unavailable.into_response();
    }
    let submission = matches!(&action, Some(Action::RequestPermission(permission)) if permission.tool_call == "first");
    if submission
        && (matches!(fault, Fault::RejectAllAttempts)
            || (matches!(fault, Fault::LoseReplayReply) && !armed.swap(true, Ordering::SeqCst)))
    {
        return unavailable.into_response();
    }
    let read = request.uri().path().ends_with("/GetThread");
    if submission && matches!(fault, Fault::StallRead) {
        armed.store(true, Ordering::SeqCst);
    }
    if matches!(fault, Fault::HoldClear) && matches!(action, Some(Action::ClearPermission(_))) {
        gate.stalled.notify_one();
        gate.resume.notified().await;
    }
    let response = next.run(request).await;
    if submission && matches!(fault, Fault::LoseReplayReply) {
        gate.replay_accepted
            .store(response.status().is_success(), Ordering::SeqCst);
        return unavailable.into_response();
    }
    if submission && matches!(fault, Fault::LoseSubmissionReplyAndRejectFirstClear) {
        return unavailable.into_response();
    }
    if (submission && matches!(fault, Fault::StallSubmission))
        || (read && matches!(fault, Fault::StallRead) && armed.swap(false, Ordering::SeqCst))
    {
        gate.stalled.notify_one();
        std::future::pending::<()>().await;
    }
    response
}

async fn fixture(fault: Fault) -> (BoardFixture, String, u64, Arc<Gate>) {
    let gate = Arc::new(Gate::default());
    let signal = gate.clone();
    let armed = Arc::new(AtomicBool::new(matches!(
        fault,
        Fault::HoldFirstSubmission | Fault::RejectFirstClear | Fault::LoseSubmissionReplyAndRejectFirstClear
    )));
    let board = Box::pin(board_with_router(|router| {
        router.layer(axum::middleware::from_fn(move |request: Request, next: Next| {
            let signal = signal.clone();
            let armed = armed.clone();
            async move { intercept(request, next, fault, &signal, &armed).await }
        }))
    }))
    .await;
    let id = ready_task(&board, "supervised requests").await;
    let task = tasks::claim_task(
        &board.client,
        &board.board,
        RunTarget::Task(id.clone()),
        60_000,
        "worker-claim",
    )
    .await
    .unwrap()
    .unwrap()
    .0;
    tasks::record_session(&board.client, &board.board, &task, "session")
        .await
        .unwrap();
    (board, id, task.epoch(), gate)
}

fn responder(board: &BoardFixture, id: &str) -> BoardPermissionResponder {
    let responder = BoardPermissionResponder::new(board.client.clone(), board.board.clone(), WAIT);
    responder.bind_task(id, &board_domain::board::task_thread_id(id).unwrap());
    responder
}

fn identity(epoch: u64, call: &str) -> PermissionIdentity {
    PermissionIdentity {
        epoch,
        session: "session".into(),
        tool_call: call.into(),
    }
}

fn options(label: &str) -> Vec<PermissionOption> {
    vec![PermissionOption::new(
        "yes",
        label.to_owned(),
        PermissionOptionKind::AllowOnce,
    )]
}

async fn approve_pending(board: &BoardFixture, id: &str, call: &str) {
    let permission = pending_permission(board, id).await;
    assert_eq!(permission.tool_call, call);
    board.client.change_task(approve(board, id, &permission)).await.unwrap();
}

async fn cancel_stalled(fault: Fault) {
    let (board, id, epoch, gate) = fixture(fault).await;
    let worker = responder(&board, &id);
    let cancel = async {
        gate.stalled.notified().await;
        worker.cancel();
    };
    let result = tokio::time::timeout(WAIT / 2, async {
        tokio::join!(worker.request(identity(epoch, "first"), options("Allow")), cancel).0
    })
    .await;
    assert_eq!(result, Ok(Err(PermissionError::Cancelled)));
    assert!(
        thread(&board, &id)
            .await
            .task
            .as_option()
            .unwrap()
            .permission
            .as_option()
            .is_none()
    );
}

#[tokio::test]
async fn permission_worker_cancels_during_submission() {
    cancel_stalled(Fault::StallSubmission).await;
}

#[tokio::test]
async fn permission_worker_cancels_during_read() {
    cancel_stalled(Fault::StallRead).await;
}

#[tokio::test]
async fn permission_worker_fences_a_submission_arriving_after_an_empty_read() {
    let (board, id, epoch, gate) = fixture(Fault::HoldFirstSubmission).await;
    let worker = responder(&board, &id);
    let cancel = async {
        gate.stalled.notified().await;
        worker.cancel();
    };
    let first = worker.request(identity(epoch, "first"), options("Allow"));
    let (result, ()) = tokio::time::timeout(WAIT, async { tokio::join!(first, cancel) })
        .await
        .unwrap();
    assert_eq!(result, Err(PermissionError::Cancelled));

    // Deliver the original write after cancellation and the worker's reconciliation.
    let delayed = gate.delayed.lock().unwrap().take().unwrap();
    board.client.change_task(delayed).await.unwrap();
    assert!(thread(&board, &id).await.task.permission.as_option().is_none());
    let next = worker.request(identity(epoch, "second"), options("Allow"));
    let (answer, ()) = tokio::time::timeout(WAIT, async {
        tokio::join!(next, approve_pending(&board, &id, "second"))
    })
    .await
    .unwrap();
    assert_eq!(answer.unwrap().option_id, "yes");
}

#[tokio::test]
async fn permission_worker_cleans_up_a_committed_replay_after_losing_its_reply() {
    let (board, id, epoch, gate) = fixture(Fault::LoseReplayReply).await;
    let worker = responder(&board, &id);
    let result = worker.request(identity(epoch, "first"), options("Allow")).await;
    assert_eq!(result, Err(PermissionError::Stale));
    assert!(gate.replay_accepted.load(Ordering::SeqCst));
    assert!(thread(&board, &id).await.task.permission.as_option().is_none());
}

#[tokio::test]
async fn permission_worker_preserves_the_fence_after_an_unconfirmed_replay() {
    let (board, id, epoch, _) = fixture(Fault::RejectAllAttempts).await;
    let worker = responder(&board, &id);
    let first = worker.request(identity(epoch, "first"), options("Allow")).await;
    assert_eq!(first, Err(PermissionError::Stale));
    let second = tokio::time::timeout(WAIT / 2, worker.request(identity(epoch, "second"), options("Allow"))).await;
    assert_eq!(second, Ok(Err(PermissionError::Stale)));
    assert!(thread(&board, &id).await.task.permission.as_option().is_none());
}

#[tokio::test]
async fn permission_worker_preserves_an_approval_when_cleanup_crosses_the_deadline() {
    let (board, id, epoch, gate) = fixture(Fault::HoldClear).await;
    let timeout = Duration::from_secs(2);
    let worker = BoardPermissionResponder::new(board.client.clone(), board.board.clone(), timeout);
    worker.bind_task(&id, &board_domain::board::task_thread_id(&id).unwrap());
    let first = worker.request(identity(epoch, "first"), options("Allow"));
    let deadline = tokio::time::Instant::now() + timeout;
    let review_then_release = async {
        approve_pending(&board, &id, "first").await;
        gate.stalled.notified().await;
        tokio::time::sleep_until(deadline + Duration::from_millis(50)).await;
        gate.resume.notify_one();
    };
    let (result, ()) = tokio::time::timeout(WAIT, async { tokio::join!(first, review_then_release) })
        .await
        .unwrap();
    assert_eq!(result.map(|answer| answer.option_id), Ok("yes".to_owned()));
    assert!(thread(&board, &id).await.task.permission.as_option().is_none());
}

#[tokio::test]
async fn permission_worker_fences_a_selection_cancelled_during_cleanup() {
    let (board, id, epoch, gate) = fixture(Fault::HoldClear).await;
    let worker = responder(&board, &id);
    let first = worker.request(identity(epoch, "first"), options("Allow"));
    let review_then_cancel = async {
        approve_pending(&board, &id, "first").await;
        gate.stalled.notified().await;
        worker.cancel();
        gate.resume.notify_one();
    };
    let (result, ()) = tokio::time::timeout(WAIT, async { tokio::join!(first, review_then_cancel) })
        .await
        .unwrap();
    assert_eq!(result, Err(PermissionError::Cancelled));
    assert!(thread(&board, &id).await.task.permission.as_option().is_none());
}

async fn recover_clear(fault: Fault) {
    let (board, id, epoch, _) = fixture(fault).await;
    let worker = responder(&board, &id);
    let first = worker.request(identity(epoch, "first"), options("Allow"));
    if matches!(fault, Fault::RejectFirstClear) {
        let (answer, ()) = tokio::join!(first, approve_pending(&board, &id, "first"));
        assert_eq!(answer.unwrap().option_id, "yes");
    } else {
        assert_eq!(first.await, Err(PermissionError::Stale));
    }
    let state = thread(&board, &id).await;
    let pending = state.task.as_option().unwrap().permission.as_option().unwrap();
    assert_eq!(pending.tool_call, "first");
    assert!(pending.response_cancelled || pending.response_option_id == "yes");

    let second = worker.request(identity(epoch, "second"), options("Allow"));
    let reviewer = async {
        loop {
            let state = thread(&board, &id).await;
            if state
                .task
                .as_option()
                .unwrap()
                .permission
                .as_option()
                .is_some_and(|p| p.tool_call == "second")
            {
                approve_pending(&board, &id, "second").await;
                return;
            }
            tokio::task::yield_now().await;
        }
    };
    tokio::pin!(second);
    let result = tokio::select! {
        answer = &mut second => answer,
        () = reviewer => second.await,
    };
    assert_eq!(result.map(|answer| answer.option_id), Ok("yes".to_owned()));
    assert!(
        thread(&board, &id)
            .await
            .task
            .as_option()
            .unwrap()
            .permission
            .as_option()
            .is_none()
    );
}

#[tokio::test]
async fn permission_worker_recovers_failed_clear_after_approval() {
    recover_clear(Fault::RejectFirstClear).await;
}

#[tokio::test]
async fn permission_worker_recovers_failed_clear_after_lost_submission_reply() {
    recover_clear(Fault::LoseSubmissionReplyAndRejectFirstClear).await;
}

#[tokio::test]
async fn permission_worker_rejected_duplicate_cannot_clear_another_waiter() {
    let (board, id, epoch, _) = fixture(Fault::None).await;
    let owner = responder(&board, &id);
    let other = responder(&board, &id);
    let first = owner.request(identity(epoch, "first"), options("Allow"));
    let review = async {
        let permission = pending_permission(&board, &id).await;
        let duplicate = other.request(identity(epoch, "first"), options("Different")).await;
        assert_eq!(duplicate, Err(PermissionError::Stale));
        let state = thread(&board, &id).await;
        assert_eq!(
            state.task.as_option().unwrap().permission.as_option(),
            Some(&permission)
        );
        board
            .client
            .change_task(approve(&board, &id, &permission))
            .await
            .unwrap();
    };
    let (answer, ()) = tokio::join!(first, review);
    assert_eq!(answer.unwrap().option_id, "yes");
}

#[tokio::test]
async fn permission_worker_rejects_overlapping_and_replayed_callbacks() {
    let (board, id, epoch, _) = fixture(Fault::None).await;
    let worker = responder(&board, &id);
    let first = worker.request(identity(epoch, "first"), options("Allow"));
    let review = async {
        let permission = pending_permission(&board, &id).await;
        let duplicate = worker.request(identity(epoch, "first"), options("Different")).await;
        assert_eq!(duplicate, Err(PermissionError::Replaced));
        board
            .client
            .change_task(approve(&board, &id, &permission))
            .await
            .unwrap();
    };
    let (answer, ()) = tokio::join!(first, review);
    assert_eq!(answer.unwrap().option_id, "yes");
    let replay = worker.request(identity(epoch, "first"), options("Allow")).await;
    assert_eq!(replay, Err(PermissionError::Stale));
}
