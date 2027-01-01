#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use board_domain::board::{BoardAction, BoardCommand};
use board_domain::task::{TaskCommand, TaskStatusCase};
use board_domain::thread::{Content, Labels, ThreadAction, ThreadCommand};
use board_runtime::Store;

const BOARD: &str = "brd_01jd0000000000000000000000";
const THREAD: &str = "thr_01jd0000000000000000000001";

fn command(actor: &str, key: &str, action: ThreadAction) -> ThreadCommand {
    ThreadCommand {
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: false,
        thread_id: THREAD.into(),
        actor: actor.into(),
        idempotency_key: Some(key.into()),
        action,
    }
}

#[tokio::test]
async fn reply_ids_reject_cross_thread_races_and_failed_validation_does_not_reserve() {
    const SECOND: &str = "thr_01jd0000000000000000000002";
    const MESSAGE: &str = "msg_01jd0000000000000000000001";
    const RETRY: &str = "msg_01jd0000000000000000000002";
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    store
        .board(
            &BoardCommand::new(
                BOARD,
                &BoardAction::Create {
                    name: "Messages".into(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    for thread in [THREAD, SECOND] {
        let mut cmd = command(
            "ada",
            "post",
            ThreadAction::Post {
                channel: "dev".into(),
                content: Content::default(),
                labels: Labels::new(),
            },
        );
        cmd.thread_id = thread.into();
        store.thread(BOARD, &cmd).await.unwrap();
    }
    let reply = |thread: &str, id: &str, after: Option<String>| {
        let mut cmd = command(
            "ada",
            id,
            ThreadAction::Reply {
                no_sync: None,
                reply_to: None,
                id: id.into(),
                after,
                content: Content::default(),
                labels: Labels::new(),
            },
        );
        cmd.thread_id = thread.into();
        cmd
    };
    let a = reply(THREAD, MESSAGE, None);
    let b = reply(SECOND, MESSAGE, None);
    let (one, two) = tokio::join!(store.thread(BOARD, &a), store.thread(BOARD, &b));
    assert_ne!(one.is_ok(), two.is_ok());
    let x = store.thread_state(BOARD, THREAD).await.unwrap();
    let y = store.thread_state(BOARD, SECOND).await.unwrap();
    assert_ne!(x.message(MESSAGE).is_some(), y.message(MESSAGE).is_some());
    let invalid = reply(THREAD, RETRY, Some("missing-anchor".into()));
    assert!(store.thread(BOARD, &invalid).await.is_err());
    assert!(store.thread(BOARD, &reply(SECOND, RETRY, None)).await.is_ok());
}

#[tokio::test]
async fn commands_survive_reconnect_and_scope_concurrent_claims_to_one_thread() {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    let board = store
        .board(
            &BoardCommand::new(
                BOARD,
                &BoardAction::Create {
                    name: "Coordination".into(),
                },
            )
            .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(board.state.name(), Some("Coordination"));
    let task = command(
        "ada",
        "create",
        ThreadAction::CreateTask {
            assignee: None,
            channel: "dev/review".into(),
            content: Content {
                markdown: "Review patch".into(),
                ..Default::default()
            },
            labels: Labels::new(),
            needs: Default::default(),
        },
    );
    let posted = store.thread(BOARD, &task).await.unwrap();
    assert!(posted.stream_position > board.stream_position);
    assert!(posted.state.task().is_some_and(|task| task.status().is_ready()));
    drop(store);
    let store = Store::open(js.clone()).await.unwrap();
    assert_eq!(store.board_state(BOARD).await.unwrap().name(), Some("Coordination"));
    let before = js
        .get_stream("BOARD_EVENTS")
        .await
        .unwrap()
        .info()
        .await
        .unwrap()
        .state
        .messages;
    let _redelivery = store.thread(BOARD, &task).await;
    let after = js
        .get_stream("BOARD_EVENTS")
        .await
        .unwrap()
        .info()
        .await
        .unwrap()
        .state
        .messages;
    assert_eq!(before, after, "command redelivery must not append another event");

    let claim = ThreadAction::Task {
        command: TaskCommand::Claim { lease_ms: 30 },
        now_ms: 10,
    };
    let first = command("ada", "ada-claim", claim.clone());
    let second = command("bea", "bea-claim", claim);
    let (a, b) = tokio::join!(store.thread(BOARD, &first), store.thread(BOARD, &second));
    let (actor, won) = match (a, b) {
        (Ok(won), Err(_)) => ("ada", won),
        (Err(_), Ok(won)) => ("bea", won),
        _ => panic!("exactly one racing claimant must win"),
    };
    assert_eq!(won.events.first().change.kind(), "task.claimed");
    assert!(won.stream_position > posted.stream_position);
    let replay = store.thread_state(BOARD, THREAD).await.unwrap();
    let task = replay.task().unwrap();
    let Some(TaskStatusCase::Claimed(claimed)) = task.status().case() else {
        panic!("winning lease must survive replay");
    };
    let lease = claimed.lease.as_option().unwrap();
    assert_eq!(lease.holder, actor);
    assert_eq!(task.attempts(), 1);
    let release = command(
        actor,
        "release",
        ThreadAction::Task {
            command: TaskCommand::Release { epoch: lease.epoch },
            now_ms: 11,
        },
    );
    let released = store.thread(BOARD, &release).await.unwrap();
    assert_eq!(
        released
            .events
            .iter()
            .map(|event| event.change.kind())
            .collect::<Vec<_>>(),
        ["task.released", "task.ready"]
    );
    assert!(
        store
            .thread_state(BOARD, THREAD)
            .await
            .unwrap()
            .task()
            .is_some_and(|task| task.status().is_ready())
    );
}
