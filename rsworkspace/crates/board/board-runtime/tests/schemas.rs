#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use board_domain::thread::{Block, Content, ThreadAction, ThreadCommand};
use board_runtime::Store;
use serde_json::json;

#[tokio::test]
async fn registration_is_immutable_and_writes_validate_against_the_requested_version() {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    let registry = &store.schemas;
    let numeric = json!({"type":"integer"});
    let (a, b) = tokio::join!(
        registry.register("score@1", numeric.clone()),
        registry.register("score@1", numeric.clone())
    );
    a.unwrap();
    b.unwrap();
    assert!(registry.register("score@1", json!({"type":"string"})).await.is_err());
    registry.register("score@2", json!({"type":"string"})).await.unwrap();
    assert_eq!(registry.get("score@1").await.unwrap(), numeric);
    for invalid in ["score", "score@0", "score@01", "bad.*@1"] {
        assert!(registry.register(invalid, json!(true)).await.is_err());
    }
    let block = Block {
        schema: "score@1".into(),
        data_json: serde_json::to_string(&json!("bad")).unwrap(),
    };
    let cmd = ThreadCommand {
        actor_profile: None,
        actor_is_workload: false,
        can_write_locked: false,
        thread_id: "thr-01jd0000000000000000000001".into(),
        actor: "alice".into(),
        idempotency_key: None,
        action: ThreadAction::Post {
            channel: "test".into(),
            content: Content {
                markdown: "answer".into(),
                blocks: vec![block],
                ..Default::default()
            },
            labels: Default::default(),
        },
    };
    let board_id = "brd-01jd0000000000000000000000";
    assert!(
        store
            .thread(board_id, &cmd)
            .await
            .unwrap_err()
            .to_string()
            .contains("does not match schema")
    );
    assert!(
        store
            .thread_state(board_id, &cmd.thread_id)
            .await
            .unwrap()
            .root()
            .is_none()
    );
    registry
        .validate(&Block {
            schema: "score@1".into(),
            data_json: serde_json::to_string(&json!(42)).unwrap(),
        })
        .await
        .unwrap();
}
