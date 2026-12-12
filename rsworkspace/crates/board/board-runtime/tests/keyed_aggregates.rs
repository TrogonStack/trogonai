#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    thread::{Content, ThreadAction},
};
use board_runtime::{
    Store,
    access::Caller,
    views::{ViewError, ViewSpec},
};
use futures_util::TryStreamExt;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const BOARD: &str = "brd-01jd0000000000000000000000";
const EVENTS: &str = "trogonai.board.v1.events.tenant";

fn caller() -> Caller {
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person("ada".to_owned().try_into().unwrap()),
            groups: BTreeSet::new(),
            role_cap: [Permission::Read, Permission::Post, Permission::Manage].into(),
            delegated_cap: None,
        },
        can_create_board: true,
        profile_details: None,
        credential_until: None,
        profile: None,
    }
}

fn post(text: &str) -> ThreadAction {
    ThreadAction::Post {
        channel: "dev".into(),
        content: Content {
            markdown: text.into(),
            ..Default::default()
        },
        labels: Default::default(),
    }
}

fn spec(name: &str) -> ViewSpec {
    ViewSpec {
        description: None,
        icon: None,
        presentation: None,
        name: name.into(),
        query: "status:open".into(),
        layout: "list".into(),
        filter: None,
        inbox: None,
    }
}

async fn open(js: &async_nats::jetstream::Context) -> Store {
    let store = Store::open(js.clone()).await.unwrap();
    store
        .mutate_board(BOARD, &caller(), BoardAction::Create { name: "Review".into() })
        .await
        .unwrap();
    store
}

async fn events(js: &async_nats::jetstream::Context, subject: &str) -> usize {
    let stream = js.get_stream("BOARD_EVENTS").await.unwrap();
    let mut subjects = stream.info_with_subjects(subject).await.unwrap();
    subjects.try_next().await.unwrap().map_or(0, |(_, count)| count)
}

fn subscription_key(thread: &str) -> String {
    let caller = caller();
    let binding = serde_json::to_vec(&(BOARD, &caller.access.principal, &caller.profile, thread)).unwrap();
    URL_SAFE_NO_PAD.encode(Sha256::digest(binding))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_subscribers_append_one_subscription() {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = open(&js).await;
    let owner = caller();
    let thread = store
        .write_message(BOARD, &owner, "", None, post("hello"))
        .await
        .unwrap()
        .thread_id;
    let subject = format!("{EVENTS}.subscriptions.{}", subscription_key(&thread));
    let (first, second) = tokio::join!(
        store.set_subscription(BOARD, &owner, &thread, true),
        store.set_subscription(BOARD, &owner, &thread, true),
    );
    first.unwrap();
    second.unwrap();
    assert_eq!(events(&js, &subject).await, 1, "one subscription event");
    assert!(store.subscription(BOARD, &owner, &thread).await.unwrap().is_some());
    store.set_subscription(BOARD, &owner, &thread, false).await.unwrap();
    store.set_subscription(BOARD, &owner, &thread, false).await.unwrap();
    assert_eq!(store.subscription(BOARD, &owner, &thread).await.unwrap(), None);
    assert_eq!(events(&js, &subject).await, 2, "a repeated unsubscribe appends nothing");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_view_creators_produce_exactly_one_view() {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = open(&js).await;
    let owner = caller();
    for round in 0..8 {
        let id = format!("race-{round}");
        let (first, second) = tokio::join!(
            store.change_view(BOARD, &owner, "personal", &id, 0, Some(spec("Left"))),
            store.change_view(BOARD, &owner, "personal", &id, 0, Some(spec("Right"))),
        );
        let results = [first, second];
        assert_eq!(
            results.iter().filter(|result| result.is_ok()).count(),
            1,
            "round {round}"
        );
        let loser = results.into_iter().find_map(Result::err).unwrap();
        assert!(matches!(loser.downcast_ref::<ViewError>(), Some(ViewError::Conflict)));
    }
    assert_eq!(store.list_views(BOARD, &owner).await.unwrap().len(), 8);
}
