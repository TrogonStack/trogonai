#![cfg(feature = "test-support")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use board_domain::board::{AccessContext, Principal};
use board_runtime::{
    Store,
    pull_watchers::{InboxAck, InboxDisposition, InboxLease, InboxPushInput, PullWatcherError, SyncRegistration},
    test_support::Server,
};
use futures_util::future::join_all;
use serde_json::json;

const BOARD: &str = "brd-01jd0000000000000000000000";

#[tokio::test]
async fn inbox_import_proof_requires_a_current_unexpired_pending_lease() -> anyhow::Result<()> {
    let broker = Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let queue = store.pull_watchers().await?;
    let owner = Principal::Workload("connector".to_owned().try_into()?);
    let access = AccessContext {
        principal: owner.clone(),
        github: None,
        groups: Default::default(),
        role_cap: Default::default(),
        delegated_cap: None,
    };
    let sync = vec![SyncRegistration {
        key: "fixture".into(),
        platform: "fixture".into(),
    }];
    queue
        .register_with_sync(BOARD, &access, Default::default(), 0, None, sync)
        .await?;
    queue
        .push_inbox(BOARD, &owner, "fixture", vec![event("proof", "fixture:thread")], 100)
        .await?;
    let leased = queue.pull_inbox(BOARD, &owner, "fixture", 1, 100).await?;
    let item = leased.first().unwrap();
    let proof = || InboxLease {
        id: &item.event.id,
        lease: &item.lease,
    };
    assert_eq!(
        queue
            .verify_inbox_lease(BOARD, &owner, "fixture", proof(), 100)
            .await?
            .id,
        item.event.id
    );
    let reopened = Store::open(broker.jetstream().await).await?;
    assert_eq!(
        reopened
            .pull_watchers()
            .await?
            .verify_inbox_lease(BOARD, &owner, "fixture", proof(), 101)
            .await?
            .id,
        item.event.id
    );
    let wrong = queue
        .verify_inbox_lease(
            BOARD,
            &owner,
            "fixture",
            InboxLease {
                id: &item.event.id,
                lease: "wrong",
            },
            101,
        )
        .await
        .unwrap_err();
    assert!(matches!(wrong.downcast_ref(), Some(PullWatcherError::StaleLease)));
    assert!(
        queue
            .verify_inbox_lease("brd-01jd0000000000000000000001", &owner, "fixture", proof(), 101)
            .await
            .is_err()
    );
    let other = Principal::Workload("other".to_owned().try_into()?);
    assert!(
        queue
            .verify_inbox_lease(BOARD, &other, "fixture", proof(), 101)
            .await
            .is_err()
    );
    assert!(
        queue
            .verify_inbox_lease(BOARD, &owner, "other", proof(), 101)
            .await
            .is_err()
    );
    let expired = queue
        .verify_inbox_lease(BOARD, &owner, "fixture", proof(), 300_100)
        .await
        .unwrap_err();
    assert!(matches!(expired.downcast_ref(), Some(PullWatcherError::StaleLease)));
    let replacement = queue.pull_inbox(BOARD, &owner, "fixture", 1, 300_100).await?;
    let replacement = replacement.first().unwrap();
    assert!(
        queue
            .verify_inbox_lease(BOARD, &owner, "fixture", proof(), 300_100)
            .await
            .is_err()
    );
    let current = || InboxLease {
        id: &replacement.event.id,
        lease: &replacement.lease,
    };
    assert!(
        queue
            .verify_inbox_lease(BOARD, &owner, "fixture", current(), 300_100)
            .await
            .is_ok()
    );
    queue
        .ack_inbox(
            BOARD,
            &owner,
            "fixture",
            InboxAck {
                id: &replacement.event.id,
                lease: &replacement.lease,
                disposition: InboxDisposition::Complete,
            },
            300_100,
        )
        .await?;
    let settled = queue
        .verify_inbox_lease(BOARD, &owner, "fixture", current(), 300_100)
        .await
        .unwrap_err();
    assert!(matches!(settled.downcast_ref(), Some(PullWatcherError::NoMatch)));
    queue
        .register_with_sync(BOARD, &access, Default::default(), 1, None, vec![])
        .await?;
    let removed = queue
        .verify_inbox_lease(BOARD, &owner, "fixture", current(), 300_100)
        .await
        .unwrap_err();
    assert!(matches!(removed.downcast_ref(), Some(PullWatcherError::NoRegistration)));
    Ok(())
}

fn event(id: &str, thread: &str) -> InboxPushInput {
    InboxPushInput {
        platform_id: id.into(),
        channel: "fixture:channel".into(),
        thread: thread.into(),
        event: json!({"kind":"deleted","channel":"fixture:channel","thread":thread,"subthread":null,"message":id}),
        raw_json: Some(r#"{"preserve":1,"order":2}"#.into()),
    }
}

#[tokio::test]
async fn inbox_deduplication_and_thread_order_survive_restart() -> anyhow::Result<()> {
    let owner = Principal::Workload("connector".to_owned().try_into()?);
    let access = AccessContext {
        principal: owner.clone(),
        github: None,
        groups: Default::default(),
        role_cap: Default::default(),
        delegated_cap: None,
    };
    let broker = Server::start_restartable().await;
    let store = Store::open(broker.jetstream().await).await?;
    let queue = store.pull_watchers().await?;
    queue
        .register_with_sync(
            BOARD,
            &access,
            Default::default(),
            0,
            None,
            vec![SyncRegistration {
                key: "fixture".into(),
                platform: "fixture".into(),
            }],
        )
        .await?;
    queue
        .push_inbox(
            BOARD,
            &owner,
            "fixture",
            vec![event("one", "fixture:thread"), event("two", "fixture:thread")],
            100,
        )
        .await?;
    drop(store);
    let broker = broker.restart().await;
    let store = Store::open(broker.jetstream().await).await?;
    let queue = store.pull_watchers().await?;
    queue
        .push_inbox(BOARD, &owner, "fixture", vec![event("one", "fixture:thread")], 101)
        .await?;
    for message in ["one", "two"] {
        let leased = queue.pull_inbox(BOARD, &owner, "fixture", 50, 101).await?;
        assert_eq!(leased.len(), 1);
        let item = &leased[0];
        assert_eq!(item.event.event["message"], message);
        assert_eq!(item.event.raw_json.as_deref(), Some(r#"{"preserve":1,"order":2}"#));
        queue
            .ack_inbox(
                BOARD,
                &owner,
                "fixture",
                InboxAck {
                    id: &item.event.id,
                    lease: &item.lease,
                    disposition: InboxDisposition::Complete,
                },
                101,
            )
            .await?;
    }
    drop(store);
    let broker = broker.restart().await;
    let store = Store::open(broker.jetstream().await).await?;
    let queue = store.pull_watchers().await?;
    queue
        .push_inbox(BOARD, &owner, "fixture", vec![event("one", "fixture:thread")], 102)
        .await?;
    assert!(queue.pull_inbox(BOARD, &owner, "fixture", 50, 102).await?.is_empty());
    let history = queue
        .read_inbox(BOARD, &owner, "fixture", Some("fixture:channel"), 50)
        .await?;
    assert_eq!(
        history
            .iter()
            .map(|item| item.event["message"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["two", "one"]
    );
    Ok(())
}

#[tokio::test]
async fn competing_inbox_workers_preserve_lanes_and_fence_retried_leases_after_restart() -> anyhow::Result<()> {
    let owner = Principal::Workload("connector".to_owned().try_into()?);
    let access = AccessContext {
        principal: owner.clone(),
        github: None,
        groups: Default::default(),
        role_cap: Default::default(),
        delegated_cap: None,
    };
    let broker = Server::start_restartable().await;
    let store = Store::open(broker.jetstream().await).await?;
    let worker = Store::open(broker.jetstream().await).await?;
    let queue = store.pull_watchers().await?;
    let second = worker.pull_watchers().await?;
    queue
        .register_with_sync(
            BOARD,
            &access,
            Default::default(),
            0,
            None,
            vec![SyncRegistration {
                key: "fixture".into(),
                platform: "fixture".into(),
            }],
        )
        .await?;
    queue
        .push_inbox(
            BOARD,
            &owner,
            "fixture",
            vec![
                event("one", "fixture:thread"),
                event("two", "fixture:thread"),
                event("three", "fixture:other"),
            ],
            100,
        )
        .await?;
    let (left, right) = tokio::join!(
        queue.pull_inbox(BOARD, &owner, "fixture", 1, 100),
        second.pull_inbox(BOARD, &owner, "fixture", 1, 100)
    );
    let items: Vec<_> = left?.into_iter().chain(right?).collect();
    assert_eq!(items.len(), 2);
    assert_ne!(items[0].event.thread, items[1].event.thread);
    assert!(queue.pull_inbox(BOARD, &owner, "fixture", 50, 100).await?.is_empty());
    let first = items.iter().find(|item| item.event.event["message"] == "one").unwrap();
    drop(store);
    drop(worker);
    let broker = broker.restart().await;
    let store = Store::open(broker.jetstream().await).await?;
    let queue = store.pull_watchers().await?;
    let expired = 300_100;
    assert!(
        queue
            .pull_inbox(BOARD, &owner, "fixture", 50, expired - 1)
            .await?
            .is_empty()
    );
    let replacement = queue.pull_inbox(BOARD, &owner, "fixture", 50, expired).await?;
    let retry = replacement.iter().find(|item| item.event.id == first.event.id).unwrap();
    assert_eq!(retry.attempt, 1);
    assert_ne!(retry.lease, first.lease);
    let stale = queue
        .ack_inbox(
            BOARD,
            &owner,
            "fixture",
            InboxAck {
                id: &first.event.id,
                lease: &first.lease,
                disposition: InboxDisposition::Complete,
            },
            expired,
        )
        .await
        .unwrap_err();
    assert!(matches!(
        stale.downcast_ref::<board_runtime::pull_watchers::PullWatcherError>(),
        Some(board_runtime::pull_watchers::PullWatcherError::StaleLease)
    ));
    queue
        .ack_inbox(
            BOARD,
            &owner,
            "fixture",
            InboxAck {
                id: &retry.event.id,
                lease: &retry.lease,
                disposition: InboxDisposition::Retry,
            },
            expired,
        )
        .await?;
    assert!(
        queue
            .pull_inbox(BOARD, &owner, "fixture", 50, expired + 1_999)
            .await?
            .is_empty()
    );
    let mut at = expired + 2_000;
    let mut attempt = 2;
    loop {
        let pending = queue.pull_inbox(BOARD, &owner, "fixture", 50, at).await?;
        assert_eq!(pending.len(), 1);
        let item = &pending[0];
        assert_eq!(item.event.id, first.event.id);
        assert_eq!(item.attempt, attempt);
        queue
            .ack_inbox(
                BOARD,
                &owner,
                "fixture",
                InboxAck {
                    id: &item.event.id,
                    lease: &item.lease,
                    disposition: InboxDisposition::Retry,
                },
                at,
            )
            .await?;
        if attempt == 4 {
            break;
        }
        at += 1_000 << attempt;
        attempt += 1;
    }
    let next = queue.pull_inbox(BOARD, &owner, "fixture", 50, at).await?;
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].event.event["message"], "two");
    assert_eq!(queue.read_inbox(BOARD, &owner, "fixture", None, 50).await?.len(), 3);
    Ok(())
}

#[tokio::test]
async fn malformed_inbox_batch_is_refused_atomically_before_deduplication() -> anyhow::Result<()> {
    let owner = Principal::Workload("connector".to_owned().try_into()?);
    let access = AccessContext {
        principal: owner.clone(),
        github: None,
        groups: Default::default(),
        role_cap: Default::default(),
        delegated_cap: None,
    };
    let broker = Server::start_restartable().await;
    let store = Store::open(broker.jetstream().await).await?;
    let queue = store.pull_watchers().await?;
    queue
        .register_with_sync(
            BOARD,
            &access,
            Default::default(),
            0,
            None,
            vec![SyncRegistration {
                key: "fixture".into(),
                platform: "fixture".into(),
            }],
        )
        .await?;
    let mut invalids = Vec::new();
    invalids.push(event("", "fixture:thread"));
    invalids.push(event(&"x".repeat(301), "fixture:thread"));
    let mut invalid = event("other-channel", "fixture:thread");
    invalid.channel = "other:channel".into();
    invalid.event["channel"] = json!("other:channel");
    invalids.push(invalid);
    let mut invalid = event("mismatched", "fixture:thread");
    invalid.event["thread"] = json!("fixture:different");
    invalids.push(invalid);
    let mut invalid = event("other-subthread", "fixture:thread");
    invalid.event["subthread"] = json!("other:thread");
    invalids.push(invalid);
    let mut invalid = event("broken-raw", "fixture:thread");
    invalid.raw_json = Some("{".into());
    invalids.push(invalid);
    for invalid in invalids {
        assert!(
            queue
                .push_inbox(
                    BOARD,
                    &owner,
                    "fixture",
                    vec![event("valid", "fixture:thread"), invalid],
                    100
                )
                .await
                .is_err()
        );
        assert!(queue.read_inbox(BOARD, &owner, "fixture", None, 50).await?.is_empty());
    }
    assert!(
        queue
            .push_inbox(BOARD, &owner, "fixture", Vec::new(), 100)
            .await
            .is_err()
    );
    assert!(
        queue
            .push_inbox(
                BOARD,
                &owner,
                "fixture",
                (0..51).map(|i| event(&i.to_string(), "fixture:thread")).collect(),
                100
            )
            .await
            .is_err()
    );
    assert!(queue.pull_inbox(BOARD, &owner, "fixture", 0, 100).await.is_err());
    assert!(queue.pull_inbox(BOARD, &owner, "fixture", 51, 100).await.is_err());
    queue
        .push_inbox(
            BOARD,
            &owner,
            "fixture",
            vec![event("duplicate", "fixture:thread")],
            100,
        )
        .await?;
    let mut invalid_duplicate = event("duplicate", "fixture:thread");
    invalid_duplicate.event["subthread"] = json!("other:thread");
    assert!(
        queue
            .push_inbox(
                BOARD,
                &owner,
                "fixture",
                vec![event("new", "fixture:thread"), invalid_duplicate],
                100
            )
            .await
            .is_err()
    );
    drop(store);
    let broker = broker.restart().await;
    let store = Store::open(broker.jetstream().await).await?;
    assert_eq!(
        store
            .pull_watchers()
            .await?
            .read_inbox(BOARD, &owner, "fixture", None, 50)
            .await?
            .len(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn inbox_visibility_is_explicit_and_scoped_by_owner_board_and_key() -> anyhow::Result<()> {
    let owner = Principal::Workload("connector".to_owned().try_into()?);
    let stranger = Principal::Workload("stranger".to_owned().try_into()?);
    let access = AccessContext {
        principal: owner.clone(),
        github: None,
        groups: Default::default(),
        role_cap: Default::default(),
        delegated_cap: None,
    };
    let broker = Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let worker = Store::open(broker.jetstream().await).await?;
    let queue = store.pull_watchers().await?;
    let second = worker.pull_watchers().await?;
    queue
        .register_with_sync(
            BOARD,
            &access,
            Default::default(),
            0,
            None,
            ["fixture", "other"]
                .into_iter()
                .map(|key| SyncRegistration {
                    key: key.into(),
                    platform: "fixture".into(),
                })
                .collect(),
        )
        .await?;
    assert!(
        queue
            .push_inbox(
                BOARD,
                &stranger,
                "fixture",
                vec![event("secret", "fixture:thread")],
                100
            )
            .await
            .is_err()
    );
    queue
        .push_inbox(
            BOARD,
            &owner,
            "fixture",
            vec![
                event("one", "fixture:thread"),
                event("two", "fixture:thread"),
                event("three", "fixture:other"),
            ],
            100,
        )
        .await?;
    let snapshot = queue.snapshot(BOARD, &owner).await?;
    let candidates = snapshot.inbox_claimable("fixture", 100);
    assert_eq!(candidates.len(), 2);
    let head = candidates.iter().find(|item| item.event["message"] == "one").unwrap();
    assert!(snapshot.inbox_event("other", &head.id).is_none());
    assert!(
        queue
            .snapshot(BOARD, &stranger)
            .await?
            .inbox_event("fixture", &head.id)
            .is_none()
    );
    assert!(
        queue
            .snapshot("brd-01jd0000000000000000000001", &owner)
            .await?
            .inbox_event("fixture", &head.id)
            .is_none()
    );
    assert!(
        queue
            .pull_inbox_visible(BOARD, &owner, "fixture", 50, 100, &[])
            .await?
            .is_empty()
    );
    let allowed = vec![head.id.clone()];
    let (left, right) = tokio::join!(
        queue.pull_inbox_visible(BOARD, &owner, "fixture", 50, 100, &allowed),
        second.pull_inbox_visible(BOARD, &owner, "fixture", 50, 100, &allowed)
    );
    let leased: Vec<_> = left?.into_iter().chain(right?).collect();
    assert_eq!(leased.len(), 1);
    let item = &leased[0];
    assert_eq!(item.event.id, head.id);
    assert!(
        queue
            .ack_inbox(
                BOARD,
                &owner,
                "other",
                InboxAck {
                    id: &item.event.id,
                    lease: &item.lease,
                    disposition: InboxDisposition::Complete
                },
                100
            )
            .await
            .is_err()
    );
    queue
        .ack_inbox(
            BOARD,
            &owner,
            "fixture",
            InboxAck {
                id: &item.event.id,
                lease: &item.lease,
                disposition: InboxDisposition::Complete,
            },
            100,
        )
        .await?;
    assert!(
        queue
            .pull_inbox_visible(BOARD, &owner, "fixture", 50, 100, &allowed)
            .await?
            .is_empty()
    );
    assert_eq!(
        queue
            .snapshot(BOARD, &owner)
            .await?
            .inbox_claimable("fixture", 100)
            .len(),
        2
    );
    queue.register(BOARD, &access, Default::default(), 0).await?;
    assert!(queue.pull_inbox(BOARD, &owner, "fixture", 50, 100).await.is_err());
    assert!(queue.read_inbox(BOARD, &owner, "fixture", None, 50).await.is_err());
    Ok(())
}

#[tokio::test]
async fn inbox_history_accepts_five_hundred_and_exposes_uncapped_borrowed_entries() -> anyhow::Result<()> {
    let owner = Principal::Workload("connector".to_owned().try_into()?);
    let access = AccessContext {
        principal: owner.clone(),
        github: None,
        groups: Default::default(),
        role_cap: Default::default(),
        delegated_cap: None,
    };
    let broker = Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let queue = store.pull_watchers().await?;
    queue
        .register_with_sync(
            BOARD,
            &access,
            Default::default(),
            0,
            None,
            ["fixture", "other"]
                .into_iter()
                .map(|key| SyncRegistration {
                    key: key.into(),
                    platform: "fixture".into(),
                })
                .collect(),
        )
        .await?;
    assert!(queue.read_inbox(BOARD, &owner, "fixture", None, 51).await?.is_empty());
    let mut events = (0..501).map(|index| {
        let channel = if index % 2 == 0 { "fixture:even" } else { "fixture:odd" };
        let mut input = event(&index.to_string(), "fixture:thread");
        input.channel = channel.into();
        input.event["channel"] = json!(channel);
        input
    });
    loop {
        let batch: Vec<_> = events.by_ref().take(50).collect();
        if batch.is_empty() {
            break;
        }
        queue.push_inbox(BOARD, &owner, "fixture", batch, 100).await?;
    }
    for limit in [51, 100, 499, 500] {
        let history = queue.read_inbox(BOARD, &owner, "fixture", None, limit).await?;
        assert_eq!(history.len(), limit);
        assert_eq!(history[0].event["message"], "500");
    }
    assert!(queue.read_inbox(BOARD, &owner, "fixture", None, 501).await.is_err());
    let snapshot = queue.snapshot(BOARD, &owner).await?;
    assert_eq!(snapshot.inbox_history("fixture", None)?.count(), 501);
    let selected: Vec<_> = snapshot
        .inbox_history("fixture", Some("fixture:even"))?
        .take(2)
        .map(|entry| entry.event["message"].as_str().unwrap())
        .collect();
    assert_eq!(selected, ["500", "498"]);
    assert_eq!(snapshot.inbox_history("other", None)?.count(), 0);
    assert!(snapshot.inbox_history("missing", None).is_err());
    queue.register(BOARD, &access, Default::default(), 0).await?;
    assert!(
        queue
            .snapshot(BOARD, &owner)
            .await?
            .inbox_history("fixture", None)
            .is_err()
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_inbox_pushes_record_each_platform_event_once() -> anyhow::Result<()> {
    let owner = Principal::Workload("connector".to_owned().try_into()?);
    let access = AccessContext {
        principal: owner.clone(),
        github: None,
        groups: Default::default(),
        role_cap: Default::default(),
        delegated_cap: None,
    };
    let broker = Server::start().await;
    let first = Store::open(broker.jetstream().await).await?;
    let second = Store::open(broker.jetstream().await).await?;
    let sync = vec![SyncRegistration {
        key: "fixture".into(),
        platform: "fixture".into(),
    }];
    first
        .pull_watchers()
        .await?
        .register_with_sync(BOARD, &access, Default::default(), 0, None, sync)
        .await?;
    let queues = [first.pull_watchers().await?, second.pull_watchers().await?];
    let pushes = (0..6).map(|index| {
        let batch = vec![
            event("shared", "fixture:thread"),
            event(&format!("own-{index}"), "fixture:thread"),
        ];
        queues[index % 2].push_inbox(BOARD, &owner, "fixture", batch, 100)
    });
    for pushed in join_all(pushes).await {
        pushed?;
    }
    let history = queues[0].read_inbox(BOARD, &owner, "fixture", None, 500).await?;
    let platform_ids: Vec<_> = history
        .iter()
        .map(|item| item.event["message"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(history.len(), 7, "{platform_ids:?}");
    assert_eq!(platform_ids.iter().filter(|id| *id == "shared").count(), 1);
    Ok(())
}
