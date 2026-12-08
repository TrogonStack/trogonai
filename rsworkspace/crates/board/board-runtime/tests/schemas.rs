#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use board_domain::thread::{Block, Content, ThreadAction, ThreadCommand};
use board_runtime::{Store, schema::SchemaError};
use futures_util::future::join_all;
use serde_json::json;
use trogon_decider_nats::TROGON_EVENT_TYPE;

const STREAM: &str = "BOARD_SCHEMAS";
const SCORE: &str = "trogonai.board.v1.schemas.score";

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

#[tokio::test]
async fn legacy_json_versions_replay_and_accept_new_versions() -> anyhow::Result<()> {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let registry = &store.schemas;
    js.publish(
        SCORE,
        serde_json::to_vec(&json!({"version": 1, "definition": {"type": "integer"}}))?.into(),
    )
    .await?
    .await?;

    assert_eq!(registry.get("score@1").await?, json!({"type": "integer"}));
    registry.register("score@1", json!({"type": "integer"})).await?;
    let conflict = registry
        .register("score@1", json!({"type": "string"}))
        .await
        .unwrap_err();
    assert!(matches!(conflict.downcast_ref(), Some(SchemaError::DefinitionConflict)));
    registry.register("score@2", json!({"type": "string"})).await?;
    assert_eq!(registry.get("score@2").await?, json!({"type": "string"}));

    let mut stream = js.get_stream(STREAM).await?;
    assert_eq!(stream.info().await?.state.messages, 2);
    let appended = stream.get_last_raw_message_by_subject(SCORE).await?;
    assert!(
        appended.headers.get(TROGON_EVENT_TYPE).is_some(),
        "new versions are appended as typed decider events"
    );
    Ok(())
}

#[tokio::test]
async fn concurrent_version_registrations_record_each_version_once() -> anyhow::Result<()> {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let stores = join_all((0..8).map(|_| Store::open(js.clone()))).await;
    let stores = stores.into_iter().collect::<Result<Vec<_>, _>>()?;

    let identical = join_all(
        stores
            .iter()
            .map(|store| store.schemas.register("score@1", json!({"type": "integer"}))),
    )
    .await;
    assert!(identical.iter().all(Result::is_ok), "{identical:?}");

    let conflicting = join_all(stores.iter().enumerate().map(|(index, store)| {
        store
            .schemas
            .register("score@2", json!({"type": "integer", "maximum": index}))
    }))
    .await;
    let winners = conflicting.iter().filter(|result| result.is_ok()).count();
    assert_eq!(winners, 1, "{conflicting:?}");
    assert!(
        conflicting
            .iter()
            .filter_map(|result| result.as_ref().err())
            .all(|error| {
                matches!(
                    error.downcast_ref(),
                    Some(SchemaError::DefinitionConflict | SchemaError::Contended)
                )
            })
    );

    let mut stream = js.get_stream(STREAM).await?;
    assert_eq!(stream.info().await?.state.messages, 2);
    Ok(())
}
