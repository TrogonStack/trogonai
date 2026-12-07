#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use board_runtime::lookup::Lookups;
use std::time::Duration;

use board_domain::{
    board::{
        AccessContext, BoardAction, BoardCommand, BoardEvent, BoardEventCase, ChannelPattern, GithubIdentity, Grant,
        Grantee, Permission, Principal,
    },
    thread::{Content, Labels, ThreadAction, ThreadCommand},
    watcher::{Owner, Target, Watcher},
};
use board_runtime::{
    Store,
    feed::{EventFilter, Feed, FeedPayload},
};

const BOARD: &str = "brd-01jd0000000000000000000000";
const OTHER: &str = "brd-01jd0000000000000000000001";
const THREAD: &str = "thr-01jd0000000000000000000001";
const REPLY: &str = "msg-01jd0000000000000000000002";

async fn board(store: &Store, action: BoardAction) {
    store
        .board(&BoardCommand {
            board_id: BOARD.into(),
            action,
        })
        .await
        .unwrap();
}

async fn thread(store: &Store, action: ThreadAction) {
    store
        .thread(
            BOARD,
            &ThreadCommand {
                actor_profile: None,
                actor_is_workload: false,
                can_write_locked: false,
                thread_id: THREAD.into(),
                actor: "ada".into(),
                idempotency_key: None,
                action,
            },
        )
        .await
        .unwrap();
}

fn content(text: &str) -> Content {
    Content {
        markdown: text.into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn watcher_registration_omits_provider_facts_from_the_feed() {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    board(
        &store,
        BoardAction::Create {
            name: "Engineering".into(),
        },
    )
    .await;
    let principal = Principal::Workload("builds".to_owned().try_into().unwrap());
    let permissions = [Permission::Read, Permission::Manage].into();
    let facts = GithubIdentity {
        repository: "acme/builds".into(),
        repository_id: "42".into(),
        workflow_ref: Some("acme/builds/.github/workflows/build.yml@refs/heads/main".into()),
        git_ref: Some("refs/heads/main".into()),
        event: Some("push".into()),
    };
    let caller = AccessContext {
        principal: principal.clone(),
        github: Some(Box::new(facts.clone())),
        groups: Default::default(),
        role_cap: permissions,
        delegated_cap: None,
    };
    board(
        &store,
        BoardAction::Grant(Grant {
            id: "manager".into(),
            pattern: ChannelPattern::Everywhere,
            grantee: Grantee::Individual(principal.clone()),
            permissions: caller.role_cap.clone(),
        }),
    )
    .await;
    let watcher_id = "build-notifications";
    board(
        &store,
        BoardAction::RegisterWatcher(Box::new(Watcher {
            id: watcher_id.into(),
            filter: EventFilter::default(),
            target: Target::Nats("board.watchers.targets.build-notifications".into()),
            owner: Owner {
                principal,
                github: Some(Box::new(facts.clone())),
                profile: None,
                delegated_cap: None,
                delegated_until: None,
            },
        })),
    )
    .await;
    let state = store.board_state(BOARD).await.unwrap();
    assert_eq!(state.watchers()[watcher_id].owner.github.as_deref(), Some(&facts));

    let registration = Feed::new(&store)
        .read(
            BOARD,
            &caller,
            None,
            &EventFilter {
                kinds: ["watcher.registered".into()].into(),
                ..Default::default()
            },
            10,
        )
        .await
        .unwrap();
    assert_eq!(registration.len(), 1);
    let FeedPayload::Board(BoardEvent {
        event: Some(BoardEventCase::WatcherRegistered(projected)),
    }) = &registration[0].event
    else {
        panic!("expected a watcher registration");
    };
    assert!(projected.watcher.as_option().is_some_and(|watcher| {
        watcher.id == watcher_id
            && watcher
                .owner
                .as_option()
                .is_some_and(|owner| owner.github.as_option().is_none())
    }));
}

#[tokio::test]
async fn ordered_reads_tails_and_waits_apply_current_grants_and_tombstones() {
    tokio::time::timeout(Duration::from_secs(30), Box::pin(exercise_feed()))
        .await
        .expect("feed operations finish");
}

async fn exercise_feed() {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    board(
        &store,
        BoardAction::Create {
            name: "Engineering".into(),
        },
    )
    .await;
    let channel: board_domain::board::ChannelPath = format!("dev/{}", "x".repeat(5500)).parse().unwrap();
    board(&store, BoardAction::CreateChannel { path: channel.clone() }).await;
    let person = Principal::Person("ada".to_owned().try_into().unwrap());
    let caller = AccessContext {
        github: None,
        principal: person.clone(),
        groups: Default::default(),
        role_cap: [Permission::Read].into(),
        delegated_cap: None,
    };
    board(
        &store,
        BoardAction::Grant(Grant {
            id: "dev-reader".into(),
            pattern: ChannelPattern::Subtree("dev".parse().unwrap()),
            grantee: Grantee::Individual(person),
            permissions: [Permission::Read].into(),
        }),
    )
    .await;
    thread(
        &store,
        ThreadAction::Post {
            channel: channel.as_str().into(),
            content: content("start @ada"),
            labels: Labels::from([("project".into(), "board".into())]),
        },
    )
    .await;
    let index = Lookups::open(&store).await.unwrap();
    assert_eq!(
        index.channels(BOARD, &caller, 10).await.unwrap(),
        std::slice::from_ref(&channel)
    );
    assert_eq!(index.actors(BOARD, &caller, None, 10).await.unwrap(), ["ada"]);
    assert_eq!(
        index.threads(BOARD, &caller, &channel, 10).await.unwrap()[0].root.id,
        THREAD
    );
    let feed = Feed::new(&store);
    let filter = EventFilter {
        thread: Some(THREAD.into()),
        ..Default::default()
    };
    let initial = feed.read(BOARD, &caller, None, &filter, 10).await.unwrap();
    assert_eq!(initial.len(), 1);
    let first = &initial[0].cursor;
    assert!(feed.read(OTHER, &caller, Some(first), &filter, 10).await.is_err());
    assert!(
        feed.read(BOARD, &caller, Some(first), &filter, 10)
            .await
            .unwrap()
            .is_empty()
    );
    let mut tail = feed.tail(BOARD, &caller, Some(first), &filter).await.unwrap();
    thread(
        &store,
        ThreadAction::Reply {
            no_sync: None,
            reply_to: None,
            id: REPLY.into(),
            after: Some(THREAD.into()),
            content: content("erase-this @worker"),
            labels: Labels::default(),
        },
    )
    .await;
    let seen = tail.next().await.unwrap();
    assert_ne!(&seen.cursor, first);
    assert_eq!(
        index.message(BOARD, &caller, REPLY).await.unwrap().unwrap().cursor,
        seen.cursor
    );
    assert_eq!(
        feed.wait_for_message(BOARD, &caller, THREAD, &filter, Duration::from_secs(1))
            .await
            .unwrap()
            .unwrap()
            .cursor,
        seen.cursor
    );
    let coordinates = server.jetstream().await.get_key_value("board-messages").await.unwrap();
    let reply_key = format!("{BOARD}.{}", URL_SAFE_NO_PAD.encode(REPLY));
    coordinates
        .put(&reply_key, 1u64.to_be_bytes().to_vec().into())
        .await
        .unwrap();
    assert!(index.message(BOARD, &caller, REPLY).await.is_err());
    coordinates.delete(&reply_key).await.unwrap();
    index.rebuild(BOARD).await.unwrap();
    assert_eq!(
        index.message(BOARD, &caller, REPLY).await.unwrap().unwrap().cursor,
        seen.cursor
    );
    let reply_filter = EventFilter {
        channel: Some(ChannelPattern::Subtree("dev".parse().unwrap())),
        mention: Some("worker".into()),
        labels: BTreeMap::from([("project".into(), "board".into())]),
        author: Some("ada".into()),
        text: Some("erase-this".into()),
        ..filter.clone()
    };
    assert_eq!(
        feed.wait(BOARD, &caller, Some(first), &reply_filter, Duration::from_secs(1))
            .await
            .unwrap()
            .unwrap()
            .cursor,
        seen.cursor
    );
    assert!(
        feed.wait(
            BOARD,
            &caller,
            Some(&seen.cursor),
            &reply_filter,
            Duration::from_millis(50)
        )
        .await
        .unwrap()
        .is_none()
    );
    thread(
        &store,
        ThreadAction::Delete {
            id: REPLY.into(),
            if_revision: Some(1),
        },
    )
    .await;
    assert!(
        feed.read(BOARD, &caller, Some(first), &reply_filter, 10)
            .await
            .unwrap()
            .is_empty()
    );
    let history = feed.read(BOARD, &caller, Some(first), &filter, 10).await.unwrap();
    assert_eq!(history.len(), 2);
    for item in history {
        let FeedPayload::Thread(event) = item.event else {
            panic!("expected thread")
        };
        assert!(event.message().is_some_and(|message| message.is_deleted()));
        assert!(event.message().is_some_and(|message| message.mentions.is_empty()));
        assert!(event.receipt().is_none());
    }
    board(
        &store,
        BoardAction::Revoke {
            grant_id: "dev-reader".into(),
        },
    )
    .await;
    assert!(index.message(BOARD, &caller, REPLY).await.unwrap().is_none());
    assert!(index.channels(BOARD, &caller, 10).await.unwrap().is_empty());
    assert!(index.actors(BOARD, &caller, Some("ada"), 10).await.unwrap().is_empty());
    assert!(index.threads(BOARD, &caller, &channel, 10).await.unwrap().is_empty());
    assert!(
        feed.read(BOARD, &caller, None, &EventFilter::default(), 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        feed.wait(BOARD, &caller, Some(first), &filter, Duration::from_millis(100))
            .await
            .unwrap()
            .is_none()
    );
}
use std::collections::BTreeMap;

