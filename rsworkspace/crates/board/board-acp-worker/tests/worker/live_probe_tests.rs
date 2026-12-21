use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use agent_client_protocol::v1::schema::SessionStatus;
use board_acp_worker::{PermissionPolicy, TaskClient, run_one};
use board_client::live_probe::{ProbeReply, ProbeRequest, probe_subject};
use futures_util::StreamExt;
use tokio_util::sync::CancellationToken;

use super::{BoardFixture, Seen, WAIT, board, ready_task, settings, thread, with_client};

/// How long a probe waits for the worker, as Board does.
const PROBE_WAIT: Duration = Duration::from_secs(2);

/// Probe the task's live run as Board does: the reply, or none in time.
async fn probe(nats: &async_nats::Client, fixture: &BoardFixture, task: &str, nonce: &str) -> Option<ProbeReply> {
    let inbox = nats.new_inbox();
    let mut replies = nats.subscribe(inbox.clone()).await.unwrap();
    let request = ProbeRequest {
        nonce: nonce.into(),
        board: fixture.board.clone(),
        task: task.into(),
    };
    nats.publish_with_reply(
        probe_subject(&fixture.board, task),
        inbox,
        serde_json::to_vec(&request).unwrap().into(),
    )
    .await
    .unwrap();
    nats.flush().await.unwrap();
    let message = tokio::time::timeout(PROBE_WAIT, replies.next()).await.ok()??;
    message
        .status
        .is_none()
        .then(|| serde_json::from_slice(&message.payload).unwrap())
}

/// Run a task that never ends its turn and call `body` once its prompt is
/// with the agent, with the task's id and a NATS client probes reach.
async fn with_running_task<F, Fut>(seen: Arc<Seen>, body: F)
where
    F: FnOnce(Arc<BoardFixture>, String, async_nats::Client) -> Fut,
    Fut: Future<Output = ()>,
{
    let fixture = Arc::new(board().await);
    let id = ready_task(&fixture, "hang forever").await;
    let nats = fixture.nats.jetstream().await.client();
    let client = TaskClient::new(PermissionPolicy::Deny);
    client.answer_live_probes(nats.clone());
    let watched = seen.clone();
    with_client(seen, client, |bridge, client| async move {
        let stop = CancellationToken::new();
        let settings = settings(&fixture, Duration::from_secs(30));
        let worker = run_one(&fixture.client, bridge.as_ref(), &client, &settings, &stop);
        let checks = async {
            tokio::time::timeout(WAIT, async {
                while watched.prompts.lock().unwrap().is_empty() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the agent gets the prompt");
            body(fixture.clone(), id, nats).await;
            stop.cancel();
        };
        let (result, ()) = tokio::time::timeout(WAIT * 2, async { tokio::join!(worker, checks) })
            .await
            .expect("the worker stops");
        result.unwrap();
    })
    .await;
}

#[tokio::test]
async fn an_open_session_answers_with_the_recorded_claim_and_session() {
    let seen = Arc::new(Seen::default());
    *seen.status.lock().unwrap() = Some(SessionStatus::Open);
    let asked = seen.clone();
    with_running_task(seen, |fixture, id, nats| async move {
        let reply = probe(&nats, &fixture, &id, "nonce-1")
            .await
            .expect("an open session answers while its prompt runs");
        let state = thread(&fixture, &id).await;
        let task = state.task.as_option().unwrap();
        let lease = task.lease.as_option().unwrap();
        assert_eq!(reply.nonce, "nonce-1");
        assert_eq!(
            (reply.board.as_str(), reply.task.as_str()),
            (fixture.board.as_str(), id.as_str())
        );
        assert_eq!(
            (reply.epoch, reply.holder.as_str()),
            (lease.epoch, lease.holder.as_str())
        );
        assert_eq!(Some(reply.session.as_str()), task.session.as_deref());
        assert!(!reply.instance.is_empty());
        // The answer came from the agent's own status, for this session.
        assert_eq!(
            asked.statuses.lock().unwrap().as_slice(),
            std::slice::from_ref(&reply.session)
        );

        let again = probe(&nats, &fixture, &id, "nonce-2").await.unwrap();
        assert_eq!((again.nonce.as_str(), again.instance), ("nonce-2", reply.instance));
        // A probe for another task, or with no nonce, is not this run's.
        assert!(probe(&nats, &fixture, "another-task", "nonce-3").await.is_none());
        assert!(probe(&nats, &fixture, &id, "").await.is_none());
    })
    .await;
}

#[tokio::test]
async fn a_saved_unsupported_or_stalled_session_status_leaves_probes_unanswered() {
    let seen = Arc::new(Seen::default());
    let control = seen.clone();
    with_running_task(seen, |fixture, id, nats| async move {
        *control.status.lock().unwrap() = Some(SessionStatus::Saved);
        assert!(probe(&nats, &fixture, &id, "saved").await.is_none());
        *control.status.lock().unwrap() = Some(SessionStatus::Other("paused".into()));
        assert!(probe(&nats, &fixture, &id, "other").await.is_none());
        *control.status.lock().unwrap() = None;
        assert!(probe(&nats, &fixture, &id, "unsupported").await.is_none());
        control.status_stalls.store(true, Ordering::SeqCst);
        *control.status.lock().unwrap() = Some(SessionStatus::Open);
        assert!(probe(&nats, &fixture, &id, "stalled").await.is_none());
        control.status_stalls.store(false, Ordering::SeqCst);
        // Each probe asked the agent; none was answered from the snapshot.
        assert!(control.statuses.lock().unwrap().len() >= 4);
        assert!(probe(&nats, &fixture, &id, "open").await.is_some());
    })
    .await;
}
