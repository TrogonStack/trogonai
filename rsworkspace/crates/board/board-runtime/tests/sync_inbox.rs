#![cfg(feature = "test-support")]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use board_domain::board::{AccessContext, Principal};
use board_runtime::{
    Store,
    pull_watchers::{InboxDisposition, InboxPushInput, SyncRegistration},
    test_support::Server,
};
use serde_json::json;

const BOARD: &str = "brd-01jd0000000000000000000000";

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
                &item.event.id,
                &item.lease,
                InboxDisposition::Complete,
                101,
            )
            .await?;
    }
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
