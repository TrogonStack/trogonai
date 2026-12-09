use board_domain::board::{BoardAction, BoardCommand};
use board_domain::thread::{Content, Labels, ThreadAction, ThreadCommand, ThreadError};

use super::is_revision_conflict;
use crate::{
    Store,
    lookup::{Lookups, reply::race_test_hook},
    lookup_index::component,
    test_support::Server,
};

const BOARD: &str = "brd-01jd0000000000000000000000";
const LEFT: &str = "thr-01jd0000000000000000000001";
const RIGHT: &str = "thr-01jd0000000000000000000002";

fn command(thread: &str, key: &str, action: ThreadAction) -> ThreadCommand {
    ThreadCommand {
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: false,
        thread_id: thread.into(),
        actor: "ada".into(),
        idempotency_key: Some(key.into()),
        action,
    }
}

fn post(thread: &str, key: &str) -> ThreadCommand {
    command(
        thread,
        key,
        ThreadAction::Post {
            channel: "dev".into(),
            content: Content::default(),
            labels: Labels::new(),
        },
    )
}

fn reply(thread: &str, key: &str, id: &str) -> ThreadCommand {
    command(
        thread,
        key,
        ThreadAction::Reply {
            no_sync: None,
            reply_to: None,
            id: id.into(),
            after: None,
            content: Content::default(),
            labels: Labels::new(),
        },
    )
}

async fn started() -> (Server, Store) {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action: BoardAction::Create { name: "OCC".into() },
        })
        .await
        .unwrap();
    for thread in [LEFT, RIGHT] {
        store.thread(BOARD, &post(thread, "post")).await.unwrap();
    }
    (server, store)
}

#[tokio::test]
async fn concurrent_writes_to_one_thread_subject_conflict() {
    let (_server, store) = started().await;
    let first = store.observe_thread(BOARD, LEFT).await.unwrap();
    let second = store.observe_thread(BOARD, LEFT).await.unwrap();
    store
        .commit_thread(BOARD, &reply(LEFT, "one", "msg-01jd0000000000000000000001"), &first)
        .await
        .unwrap();
    let error = store
        .commit_thread(BOARD, &reply(LEFT, "two", "msg-01jd0000000000000000000002"), &second)
        .await
        .unwrap_err();
    assert!(is_revision_conflict(&error), "{error:#}");
}

#[tokio::test]
async fn writes_to_other_thread_subjects_do_not_conflict() {
    let (_server, store) = started().await;
    let seen = store.observe_thread(BOARD, LEFT).await.unwrap();
    store
        .commit_thread(
            BOARD,
            &reply(RIGHT, "other", "msg-01jd0000000000000000000003"),
            &store.observe_thread(BOARD, RIGHT).await.unwrap(),
        )
        .await
        .unwrap();
    store
        .commit_thread(BOARD, &reply(LEFT, "mine", "msg-01jd0000000000000000000004"), &seen)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_reply_retried_with_the_same_idempotency_key_appends_once() {
    let (_server, store) = started().await;
    let retry = reply(LEFT, "retry", "msg-01jd0000000000000000000005");
    let landed = Box::pin(Lookups::reply(&store, BOARD, &retry)).await.unwrap();
    let again = Box::pin(Lookups::reply(&store, BOARD, &retry)).await;
    assert!(again.is_err(), "the retry must not append a second event");
    let state = store.thread_state(BOARD, LEFT).await.unwrap();
    assert!(state.message("msg-01jd0000000000000000000005").is_some());
    assert_eq!(
        state
            .messages()
            .filter(|message| message.id == "msg-01jd0000000000000000000005")
            .count(),
        1
    );
    assert_eq!(landed.events.as_slice().len(), 1);
}

/// Resets the reply race hook even when an assertion fails.
struct ReleaseHook;

impl Drop for ReleaseHook {
    fn drop(&mut self) {
        race_test_hook::set(None);
    }
}

#[tokio::test]
async fn racing_replies_with_one_idempotency_key_land_one_message() {
    let (_server, store) = started().await;
    let racer = reply(LEFT, "race", "msg-01jd0000000000000000000006");
    let _release = ReleaseHook;
    // Both writers observe the same Thread revision before either appends.
    race_test_hook::set(Some(race_test_hook::Hook::new(LEFT, 2)));
    let (first, second) = tokio::join!(
        Box::pin(Lookups::reply(&store, BOARD, &racer)),
        Box::pin(Lookups::reply(&store, BOARD, &racer)),
    );
    let outcomes = [&first, &second];
    assert_eq!(
        outcomes.iter().filter(|outcome| outcome.is_ok()).count(),
        1,
        "exactly one writer appends"
    );
    let refused = outcomes
        .iter()
        .find_map(|outcome| outcome.as_ref().err())
        .expect("the other writer settles on the first append");
    assert!(
        refused.chain().any(|cause| matches!(
            cause.downcast_ref::<ThreadError>(),
            Some(ThreadError::AlreadyApplied { .. })
        )),
        "{refused:#}"
    );
    let state = store.thread_state(BOARD, LEFT).await.unwrap();
    assert_eq!(
        state
            .messages()
            .filter(|message| message.id == "msg-01jd0000000000000000000006")
            .count(),
        1
    );
}

#[tokio::test]
async fn a_committed_legacy_claim_becomes_a_reservation_and_is_drained() {
    let (server, store) = started().await;
    let id = "msg-01jd0000000000000000000007";
    let claims = server
        .jetstream()
        .await
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: "board-message-claims".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let key = format!("{BOARD}.{}", component(id));
    claims
        .create(
            &key,
            serde_json::to_vec(&serde_json::json!({"Committed": {"thread": LEFT}}))
                .unwrap()
                .into(),
        )
        .await
        .unwrap();
    let error = Box::pin(Lookups::reply(&store, BOARD, &reply(RIGHT, "elsewhere", id)))
        .await
        .unwrap_err();
    assert!(
        error
            .chain()
            .any(|cause| matches!(cause.downcast_ref::<ThreadError>(), Some(ThreadError::MessageExists))),
        "{error:#}"
    );
    assert!(claims.get(&key).await.unwrap().is_none(), "the claim is drained");
    // The reservation, not the claim, now keeps the id with its owner.
    Box::pin(Lookups::reply(&store, BOARD, &reply(LEFT, "owner", id)))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_stale_pending_claim_never_keeps_its_message_id() {
    let (server, store) = started().await;
    let id = "msg-01jd0000000000000000000008";
    let claims = server
        .jetstream()
        .await
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: "board-message-claims".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let key = format!("{BOARD}.{}", component(id));
    let expected = store.observe_thread(BOARD, LEFT).await.unwrap().position.unwrap();
    claims
        .create(
            &key,
            serde_json::to_vec(&serde_json::json!({
                "Pending": { "expected": expected, "command": reply(LEFT, "pending", id) }
            }))
            .unwrap()
            .into(),
        )
        .await
        .unwrap();
    // The thread moves past the claim's revision, so the claimed reply can never land.
    Box::pin(Lookups::reply(
        &store,
        BOARD,
        &reply(LEFT, "unrelated", "msg-01jd0000000000000000000009"),
    ))
    .await
    .unwrap();

    // Draining the stale claim must leave the id free for a retry.
    if let Err(error) = Box::pin(Lookups::reply(&store, BOARD, &reply(RIGHT, "fresh", id))).await {
        panic!("a stale claim kept the message id: {error:#}");
    }
    assert!(claims.get(&key).await.unwrap().is_none(), "the claim is drained");
    let error = Box::pin(Lookups::reply(&store, BOARD, &reply(LEFT, "late", id)))
        .await
        .unwrap_err();
    assert!(
        error
            .chain()
            .any(|cause| matches!(cause.downcast_ref::<ThreadError>(), Some(ThreadError::MessageExists))),
        "{error:#}"
    );
}
