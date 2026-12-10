#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    board::{Permission, Principal},
    handle::{HandleError, HandleOwner},
    watcher::Owner,
};
use board_runtime::{Store, handles};
use futures_util::TryStreamExt;
use sha2::{Digest, Sha256};

const BOARD: &str = "brd-01jd0000000000000000000000";

/// A fixed expiry far in the future (2100-01-01 UTC). Deriving it from the clock on each call
/// made two owners built a second apart compare unequal, so a repeated reservation or a
/// resolved owner could mismatch the expected value.
const DELEGATED_UNTIL: u64 = 4_102_444_800;

fn owner(id: &str) -> Owner {
    Owner {
        principal: Principal::Person(id.to_owned().try_into().unwrap()),
        github: None,
        profile: None,
        delegated_cap: Some([Permission::Read].into()),
        delegated_until: Some(DELEGATED_UNTIL),
    }
}

fn holder(id: &str) -> HandleOwner {
    HandleOwner {
        board: BOARD.into(),
        owner: owner(id),
    }
}

fn key(seed: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(seed.as_bytes()))
}

async fn events(js: &async_nats::jetstream::Context, key: &str) -> usize {
    let stream = js.get_stream("BOARD_EVENTS").await.unwrap();
    let mut subjects = stream
        .info_with_subjects(format!("trogonai.board.v1.events.tenant.handles.{key}"))
        .await
        .unwrap();
    subjects.try_next().await.unwrap().map_or(0, |(_, count)| count)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_owners_racing_for_one_handle_produce_exactly_one_winner() {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    for round in 0..16 {
        let handle = key(&format!("race-{round}"));
        let (left, right) = (store.handles.clone(), store.handles.clone());
        let (left_key, right_key) = (handle.clone(), handle.clone());
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let (left_gate, right_gate) = (barrier.clone(), barrier);
        let first = tokio::spawn(async move {
            left_gate.wait().await;
            left.reserve(&left_key, holder("alice")).await
        });
        let second = tokio::spawn(async move {
            right_gate.wait().await;
            right.reserve(&right_key, holder("bruno")).await
        });
        let results = [first.await.unwrap(), second.await.unwrap()];
        let winners = results.iter().filter(|result| result.is_ok()).count();
        assert_eq!(winners, 1, "round {round}: exactly one owner wins the handle");
        let loser = results.into_iter().find_map(Result::err).unwrap();
        assert_eq!(loser.downcast_ref::<HandleError>(), Some(&HandleError::AlreadyReserved));
        assert_eq!(events(&js, &handle).await, 1, "round {round}: one reservation event");
    }
}

#[tokio::test]
async fn reserving_again_for_the_same_owner_appends_nothing() {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    let handle = key("repeat");
    store.handles.reserve(&handle, holder("alice")).await.unwrap();
    store.handles.reserve(&handle, holder("alice")).await.unwrap();
    assert_eq!(events(&js, &handle).await, 1);
}

#[tokio::test]
async fn only_the_holder_releases_an_issued_handle() {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    let token = store.handles.issue(BOARD, owner("alice")).await.unwrap();
    assert_eq!(
        store.handles.resolve(&token, BOARD).await.unwrap(),
        Some(owner("alice"))
    );
    assert_eq!(store.handles.resolve(&token, "brd-other").await.unwrap(), None);
    let denied = store.handles.release(&token, holder("bruno")).await.unwrap_err();
    assert_eq!(denied.downcast_ref::<HandleError>(), Some(&HandleError::NotOwner));
    store.handles.release(&token, holder("alice")).await.unwrap();
    assert_eq!(store.handles.resolve(&token, BOARD).await.unwrap(), None);
}

#[tokio::test]
async fn a_legacy_stored_handle_imports_once_and_never_returns_after_release() {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let legacy = js
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: "board-handles".into(),
            history: 1,
            ..Default::default()
        })
        .await
        .unwrap();
    let token = format!("{}{}", handles::PREFIX, URL_SAFE_NO_PAD.encode([7u8; 32]));
    let handle = key(&token);
    let record = serde_json::json!({ "board": BOARD, "owner": owner("alice") });
    legacy
        .put(&handle, serde_json::to_vec(&record).unwrap().into())
        .await
        .unwrap();
    let store = Store::open(js.clone()).await.unwrap();

    let (first, second) = tokio::join!(
        store.handles.resolve(&token, BOARD),
        store.handles.resolve(&token, BOARD)
    );
    assert_eq!(first.unwrap(), Some(owner("alice")));
    assert_eq!(second.unwrap(), Some(owner("alice")));
    assert_eq!(events(&js, &handle).await, 1, "the legacy record imports once");

    store.handles.release(&token, holder("alice")).await.unwrap();
    assert_eq!(store.handles.resolve(&token, BOARD).await.unwrap(), None);
    assert_eq!(events(&js, &handle).await, 2, "a released handle is not imported again");
}

#[tokio::test]
async fn an_expired_delegation_does_not_resolve() {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    let expired = Owner {
        delegated_until: Some(1),
        ..owner("alice")
    };
    let token = store.handles.issue(BOARD, expired).await.unwrap();
    assert_eq!(store.handles.resolve(&token, BOARD).await.unwrap(), None);
}
