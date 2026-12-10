use super::*;
use crate::{Store, test_support::Server};
use board_domain::{
    board::{BoardAction, BoardCommand},
    thread::{Content, Labels},
};
use std::time::Duration;

#[tokio::test]
async fn receiver_fence_races_delayed_grant_at_the_same_thread_position() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    let board = "brd-01jd0000000000000000000000";
    let id = "thr-01jd0000000000000000000001";
    store
        .board(&BoardCommand {
            board_id: board.into(),
            action: BoardAction::Create { name: "fence".into() },
        })
        .await
        .unwrap();
    let create = ThreadCommand {
        thread_id: id.into(),
        actor: "worker".into(),
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: false,
        idempotency_key: None,
        action: ThreadAction::CreateTask {
            channel: "dev".into(),
            content: Content::default(),
            labels: Labels::new(),
            needs: Default::default(),
            assignee: None,
        },
    };
    store.thread(board, &create).await.unwrap();
    let seen = store.observe_thread(board, id).await.unwrap();
    let revision = seen.state.root().unwrap().revision;
    let key = "board.claim-next.fence";
    let grant = ThreadCommand {
        idempotency_key: Some(key.into()),
        action: ThreadAction::ClaimReady {
            if_revision: revision,
            lease_ms: 1000,
            now_ms: 1,
        },
        ..create
    };
    let close = ThreadCommand {
        action: ThreadAction::CloseClaimAttempt {
            request: key.into(),
            attempt: 1,
            if_revision: revision,
        },
        ..grant.clone()
    };
    let barrier = tokio::sync::Barrier::new(2);
    let run = async |command: &ThreadCommand| {
        barrier.wait().await;
        store.commit_thread(board, command, &seen).await
    };
    let (won, closed) = tokio::join!(run(&grant), run(&close));
    assert_ne!(won.is_ok(), closed.is_ok());
    let after = store.thread_state(board, id).await.unwrap();
    let expected = if won.is_ok() { grant } else { close };
    assert_eq!(
        after.receipt("worker", key).unwrap().fingerprint.as_slice(),
        expected.fingerprint().unwrap()
    );
}

#[tokio::test]
async fn finish_pin_settles_the_winning_receiver_decision_when_a_close_races_a_grant() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    let board = "brd-01jd0000000000000000000000";
    let thread = "thr-01jd0000000000000000000001";
    store
        .board(&BoardCommand {
            board_id: board.into(),
            action: BoardAction::Create { name: "race".into() },
        })
        .await
        .unwrap();
    let create = ThreadCommand {
        actor: "worker".into(),
        thread_id: thread.into(),
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: true,
        idempotency_key: None,
        action: ThreadAction::CreateTask {
            channel: "dev".into(),
            content: Content::default(),
            labels: Labels::new(),
            needs: Default::default(),
            assignee: None,
        },
    };
    store.thread(board, &create).await.unwrap();
    let lock = ThreadCommand {
        action: ThreadAction::Collaborate(trogonai_proto::board::threads::v1::ConversationAction {
            action: Some(trogonai_proto::board::threads::v1::ConversationLock { reason: None }.into()),
        }),
        ..create
    };
    let locked = store.thread(board, &lock).await.unwrap();
    let queue = TaskQueue::open(&store).await.unwrap();
    let req = ClaimNext {
        actor: "worker".into(),
        channel: "dev".into(),
        labels: Default::default(),
        lease_ms: 1000,
        wait_ms: 0,
        idempotency_key: "race".into(),
    };
    let id = claim_id(&req).unwrap();
    queue
        .open_claim(board, &id, "unused", &req, Opening::Existing)
        .await
        .unwrap();
    let pin = v1::ClaimPinned {
        attempt: 1,
        thread: thread.into(),
        root_revision: locked.state.root().unwrap().revision,
        now_ms: 1,
    };
    queue.advance_claim(board, &id, pin.clone()).await.unwrap();
    let (_, seq) = queue.claim_state(board, &id).await.unwrap();
    let barrier = tokio::sync::Barrier::new(2);
    let run = async |manage| {
        barrier.wait().await;
        queue.finish_pin(board, &id, &req, (&pin, seq), manage, false).await
    };
    let (grant, close) = tokio::join!(run(true), run(false));
    grant.unwrap();
    close.unwrap();
    queue
        .finish_pin(board, &id, &req, (&pin, seq), true, false)
        .await
        .unwrap();
    let after = store.thread_state(board, thread).await.unwrap();
    let (state, _) = queue.claim_state(board, &id).await.unwrap();
    assert!(matches!(
        (state, after.task().unwrap().attempts()),
        (TaskClaimState::Won { .. }, 1) | (TaskClaimState::Idle { last_attempt: 1, .. }, 0)
    ));
}

#[tokio::test]
async fn overflowing_lease_rejects_new_claims_and_retires_existing_pins() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    let board = "brd-01jd0000000000000000000000";
    let thread = "thr-01jd0000000000000000000001";
    store
        .board(&BoardCommand {
            board_id: board.into(),
            action: BoardAction::Create { name: "leases".into() },
        })
        .await
        .unwrap();
    let task = store
        .thread(
            board,
            &ThreadCommand {
                actor: "worker".into(),
                thread_id: thread.into(),
                actor_profile: None,
                actor_is_workload: false,
                can_write_locked: false,
                idempotency_key: None,
                action: ThreadAction::CreateTask {
                    channel: "dev".into(),
                    content: Content::default(),
                    labels: Labels::new(),
                    needs: Default::default(),
                    assignee: None,
                },
            },
        )
        .await
        .unwrap();
    let req = ClaimNext {
        actor: "worker".into(),
        channel: "dev".into(),
        labels: Default::default(),
        lease_ms: u64::MAX,
        wait_ms: 0,
        idempotency_key: "invalid".into(),
    };
    let queue = TaskQueue::open(&store).await.unwrap();
    let id = claim_id(&req).unwrap();
    let error = queue.claim_next(board, &req).await.unwrap_err();
    assert_eq!(
        error.downcast_ref::<board_domain::task::TaskError>(),
        Some(&board_domain::task::TaskError::InvalidDuration)
    );
    assert_eq!(queue.claim_state(board, &id).await.unwrap().0, TaskClaimState::Empty);
    queue
        .open_claim(board, &id, "unused", &req, Opening::Existing)
        .await
        .unwrap();
    queue
        .advance_claim(
            board,
            &id,
            v1::ClaimPinned {
                attempt: 1,
                thread: thread.into(),
                root_revision: task.state.root().unwrap().revision,
                now_ms: 1,
            },
        )
        .await
        .unwrap();
    let error = queue.claim_next(board, &req).await.unwrap_err();
    assert_eq!(
        error.downcast_ref::<board_domain::task::TaskError>(),
        Some(&board_domain::task::TaskError::InvalidDuration)
    );
    assert!(matches!(
        queue.claim_state(board, &id).await.unwrap().0,
        TaskClaimState::Idle { last_attempt: 1, .. }
    ));
    assert_eq!(
        store
            .thread_state(board, thread)
            .await
            .unwrap()
            .task()
            .unwrap()
            .attempts(),
        0
    );
}

const RETENTION_BOARD: &str = "brd-01jd0000000000000000000000";
const FIRST_TASK: &str = "thr-01jd0000000000000000000001";
const SECOND_TASK: &str = "thr-01jd0000000000000000000002";
const LONG_RETENTION: Duration = Duration::from_secs(3600);

async fn board_with_tasks(store: &Store, tasks: &[&str]) -> Vec<u64> {
    store
        .board(&BoardCommand {
            board_id: RETENTION_BOARD.into(),
            action: BoardAction::Create {
                name: "retention".into(),
            },
        })
        .await
        .unwrap();
    let mut revisions = Vec::new();
    for task in tasks {
        let created = store
            .thread(
                RETENTION_BOARD,
                &ThreadCommand {
                    actor: "planner".into(),
                    thread_id: (*task).into(),
                    actor_profile: None,
                    actor_is_workload: false,
                    can_write_locked: false,
                    idempotency_key: None,
                    action: ThreadAction::CreateTask {
                        channel: "dev".into(),
                        content: Content::default(),
                        labels: Labels::new(),
                        needs: Default::default(),
                        assignee: None,
                    },
                },
            )
            .await
            .unwrap();
        revisions.push(created.state.root().unwrap().revision);
    }
    revisions
}

fn claim_request(key: &str) -> ClaimNext {
    ClaimNext {
        actor: "worker".into(),
        channel: "dev".into(),
        labels: Default::default(),
        lease_ms: 60_000,
        wait_ms: 0,
        idempotency_key: key.into(),
    }
}

async fn claim_subject_count(store: &Store) -> usize {
    let mut subjects = store
        .stream()
        .info_with_subjects(claim_subject(RETENTION_BOARD, "*"))
        .await
        .unwrap();
    let mut count = 0;
    while let Some(subject) = subjects.next().await {
        subject.unwrap();
        count += 1;
    }
    count
}

#[tokio::test]
async fn retention_purges_won_claims_only_after_the_window() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    board_with_tasks(&store, &[FIRST_TASK]).await;
    let queue = TaskQueue::open(&store).await.unwrap();
    let req = claim_request("won");
    let id = claim_id(&req).unwrap();
    assert_eq!(
        queue.claim_next(RETENTION_BOARD, &req).await.unwrap().unwrap().0,
        FIRST_TASK
    );

    let recent = queue
        .purge_settled_claims(RETENTION_BOARD, LONG_RETENTION)
        .await
        .unwrap();
    assert_eq!(recent, ClaimRetention { purged: 0, retained: 1 });
    assert!(matches!(
        queue.claim_state(RETENTION_BOARD, &id).await.unwrap().0,
        TaskClaimState::Won { .. }
    ));

    let settled = queue
        .purge_settled_claims(RETENTION_BOARD, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(settled, ClaimRetention { purged: 1, retained: 0 });
    assert_eq!(
        queue.claim_state(RETENTION_BOARD, &id).await.unwrap(),
        (TaskClaimState::Empty, 0)
    );
    assert_eq!(claim_subject_count(&store).await, 0);
}

#[tokio::test]
async fn retention_keeps_open_and_pinned_claims() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    let revisions = board_with_tasks(&store, &[FIRST_TASK]).await;
    let queue = TaskQueue::open(&store).await.unwrap();
    let open = claim_request("open");
    let open_id = claim_id(&open).unwrap();
    queue
        .open_claim(RETENTION_BOARD, &open_id, "unused", &open, Opening::Existing)
        .await
        .unwrap();
    let pinned = claim_request("pinned");
    let pinned_id = claim_id(&pinned).unwrap();
    queue
        .open_claim(RETENTION_BOARD, &pinned_id, "unused", &pinned, Opening::Existing)
        .await
        .unwrap();
    queue
        .advance_claim(
            RETENTION_BOARD,
            &pinned_id,
            v1::ClaimPinned {
                attempt: 1,
                thread: FIRST_TASK.into(),
                root_revision: revisions[0],
                now_ms: 1,
            },
        )
        .await
        .unwrap();

    let report = queue
        .purge_settled_claims(RETENTION_BOARD, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(report, ClaimRetention { purged: 0, retained: 2 });
    assert!(matches!(
        queue.claim_state(RETENTION_BOARD, &open_id).await.unwrap().0,
        TaskClaimState::Idle { last_attempt: 0, .. }
    ));
    assert!(matches!(
        queue.claim_state(RETENTION_BOARD, &pinned_id).await.unwrap().0,
        TaskClaimState::Pinned { .. }
    ));
    assert_eq!(claim_subject_count(&store).await, 2);
}

#[tokio::test]
async fn retention_lets_a_purged_key_open_a_fresh_claim() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    board_with_tasks(&store, &[FIRST_TASK, SECOND_TASK]).await;
    let queue = TaskQueue::open(&store).await.unwrap();
    let req = claim_request("reused");
    let id = claim_id(&req).unwrap();
    let first = queue.claim_next(RETENTION_BOARD, &req).await.unwrap().unwrap().0;
    queue.purge_settled_claims_tenant(Duration::ZERO).await.unwrap();

    let second = queue.claim_next(RETENTION_BOARD, &req).await.unwrap().unwrap().0;
    assert_ne!(first, second);
    let (state, _) = queue.claim_state(RETENTION_BOARD, &id).await.unwrap();
    let TaskClaimState::Won { request, pin } = state else {
        panic!("expected a won claim, got {state:?}");
    };
    assert_eq!(request, opening(&req));
    assert_eq!((pin.attempt, pin.thread.as_str()), (1, second.as_str()));
}
