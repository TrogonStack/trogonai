#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use board_runtime::{
    Store,
    board_schemas::{BoardSchemaError, DataSchema, NewSchema},
};
use futures_util::future::join_all;
use serde_json::{Value, json};
use trogon_decider_nats::TROGON_EVENT_TYPE;

const STUDIO: &str = "brd-01jd0000000000000000000000";
const LAB: &str = "brd-01jd0000000000000000000001";
const STREAM: &str = "BOARD_SCOPED_SCHEMAS";
const STUDIO_SUBJECT: &str = "trogonai.board.v1.scoped_schemas.brd-01jd0000000000000000000000";

fn schema(name: &str, version: u32) -> NewSchema {
    NewSchema {
        name: name.into(),
        version,
        description: Some("A sandbox event".into()),
        schema: json!({
            "type": "object",
            "properties": { "id": { "type": "string" }, "action": { "enum": ["open", "closed"] } },
            "required": ["id"],
        }),
    }
}

async fn ids(store: &Store, board: &str) -> Vec<String> {
    store
        .board_schemas
        .list(board)
        .await
        .unwrap()
        .iter()
        .map(DataSchema::id)
        .collect()
}

#[tokio::test]
async fn registry_retains_immutable_versions_on_one_board() -> anyhow::Result<()> {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let registry = &store.board_schemas;
    assert_eq!(ids(&store, STUDIO).await, ["git-commit@1", "vercel-deployment@1"]);
    let built_in = registry.get(STUDIO, "git-commit@1").await?;
    assert!(built_in.built_in());
    assert!(built_in.registered_at_ms.is_none());
    assert_eq!(
        built_in.definition.schema["properties"]["sha"]["pattern"],
        "^(?:[0-9a-f]{40}|[0-9a-f]{64})$"
    );
    assert!(matches!(
        registry
            .register(STUDIO, "alice", schema("git-commit", 2))
            .await
            .unwrap_err()
            .downcast_ref(),
        Some(BoardSchemaError::Reserved)
    ));

    store
        .schemas
        .register("sandbox@2", json!({ "type": "integer" }))
        .await?;
    let original = schema("sandbox", 2);
    let (first, second) = tokio::join!(
        registry.register(STUDIO, "alice", original.clone()),
        registry.register(STUDIO, "bob", original.clone()),
    );
    let (first, second) = (first?, second?);
    assert_ne!(first.created, second.created);
    assert_eq!(first.schema, second.schema);
    assert!(first.schema.registered_at_ms.is_some());
    assert_eq!(
        first.schema.registered_by.as_deref(),
        Some(if first.created { "alice" } else { "bob" })
    );
    let mut reordered = original.clone();
    reordered.schema = serde_json::from_str(
        r#"{"required":["id"],"properties":{"action":{"enum":["open","closed"]},"id":{"type":"string"}},"type":"object"}"#,
    )?;
    assert!(!registry.register(STUDIO, "carol", reordered).await?.created);

    let mut another_description = original.clone();
    another_description.description = None;
    let mut another_schema = original.clone();
    another_schema.schema = json!({ "type": "object", "required": ["other"] });
    for change in [another_description, another_schema] {
        assert!(matches!(
            registry
                .register(STUDIO, "carol", change)
                .await
                .unwrap_err()
                .downcast_ref(),
            Some(BoardSchemaError::ImmutableDefinition | BoardSchemaError::ImmutableDescription)
        ));
    }

    registry.register(STUDIO, "alice", schema("sandbox", 10)).await?;
    registry.register(STUDIO, "alice", schema("abc.test", 1)).await?;
    assert_eq!(
        ids(&store, STUDIO).await,
        [
            "git-commit@1",
            "vercel-deployment@1",
            "abc.test@1",
            "sandbox@2",
            "sandbox@10"
        ]
    );
    assert_eq!(ids(&store, LAB).await, ["git-commit@1", "vercel-deployment@1"]);
    assert!(matches!(
        registry.get(LAB, "sandbox@2").await.unwrap_err().downcast_ref(),
        Some(BoardSchemaError::NotFound)
    ));
    assert_eq!(store.schemas.get("sandbox@2").await?, json!({ "type": "integer" }));

    let numeric = NewSchema {
        schema: json!({"type":"object", "const": [1, 0]}),
        ..schema("numeric", 1)
    };
    let equivalent = NewSchema {
        schema: json!({"type":"object", "const": [1.0, -0.0]}),
        ..schema("numeric", 1)
    };
    assert!(registry.register(LAB, "alice", numeric).await?.created);
    assert!(!registry.register(LAB, "alice", equivalent).await?.created);

    let server = server.restart().await;
    let reopened = Store::open(server.jetstream().await).await?;
    assert_eq!(reopened.board_schemas.get(STUDIO, "sandbox@2").await?, first.schema);
    Ok(())
}

#[tokio::test]
async fn registry_rejects_unsupported_definitions_and_ids() -> anyhow::Result<()> {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let registry = &store.board_schemas;
    for id in [
        "Sandbox@1",
        "sandbox@0",
        "sandbox@01",
        "sandbox@100000",
        "sandbox",
        "sandbox@1\n",
    ] {
        assert!(matches!(
            registry.get(STUDIO, id).await.unwrap_err().downcast_ref(),
            Some(BoardSchemaError::InvalidId)
        ));
    }
    let mut too_deep = json!(true);
    for _ in 0..17 {
        too_deep = json!({ "not": too_deep });
    }
    let too_many_objects: serde_json::Map<String, Value> =
        (0..64).map(|i| (i.to_string(), json!({ "type": "string" }))).collect();
    for definition in [
        json!({ "type": "integer" }),
        json!({"type":"object","properties":{"a":{"$ref":"https://example.invalid/schema"}}}),
        json!({"type":"object","properties":{"a":{"pattern":"a+"}}}),
        json!({"type":"object","properties":{"a":{"uniqueItems":true}}}),
        json!({"type":"object","properties":{"a":{"format":"regex"}}}),
        json!({"type":"object","properties":{"a":0}}),
        json!({"type":"object","required":["a","a"]}),
        json!({"type":"object","minimum":"1"}),
        json!({"type":"object","const":{"bad\u{0}":true}}),
        json!({"type":"object","not":too_deep}),
        json!({"type":"object","const":vec![0;512]}),
        json!({"type":"object","properties":too_many_objects}),
        json!({"type":"object","title":"a".repeat(32768)}),
    ] {
        let request = NewSchema {
            schema: definition,
            ..schema("dialect", 1)
        };
        assert!(matches!(
            registry
                .register(STUDIO, "alice", request)
                .await
                .unwrap_err()
                .downcast_ref(),
            Some(BoardSchemaError::InvalidDefinition)
        ));
    }
    let valid = NewSchema {
        schema: json!({
            "type": "object",
            "properties": { "when": { "type": ["string", "null"], "format": "date-time" },
                "changes": { "type": "array", "items": true, "maxItems": 5 },
                "tag": {"anyOf":[false, {"enum": [{"$ref":"this is data"}]}]} },
            "additionalProperties": false,
        }),
        ..schema("dialect", 1)
    };
    for description in [String::new(), "schema\u{0}name".into(), "💡".repeat(1001)] {
        let request = NewSchema {
            description: Some(description),
            ..valid.clone()
        };
        assert!(matches!(
            registry
                .register(STUDIO, "alice", request)
                .await
                .unwrap_err()
                .downcast_ref(),
            Some(BoardSchemaError::InvalidDescription)
        ));
    }
    let valid = NewSchema {
        description: None,
        ..valid
    };
    assert!(registry.register(STUDIO, "alice", valid).await?.created);
    Ok(())
}

#[tokio::test]
async fn registry_cap_applies_to_each_board_under_concurrent_writes() -> anyhow::Result<()> {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let registry = &store.board_schemas;
    for version in 1..500 {
        assert!(
            registry
                .register(STUDIO, "alice", schema("fixture", version))
                .await?
                .created
        );
    }

    let other_store = Store::open(server.jetstream().await).await?;
    let (left, right) = tokio::join!(
        registry.register(STUDIO, "alice", schema("last-a", 1)),
        other_store.board_schemas.register(STUDIO, "bob", schema("last-b", 1)),
    );
    let (winner, rejected) = match (left, right) {
        (Ok(winner), Err(rejected)) | (Err(rejected), Ok(winner)) => (winner, rejected),
        other => panic!("expected one registration at the remaining slot, got {other:?}"),
    };
    assert!(winner.created);
    assert!(matches!(rejected.downcast_ref(), Some(BoardSchemaError::TooMany)));
    assert_eq!(ids(&store, STUDIO).await.len(), 502);
    assert!(
        !registry
            .register(STUDIO, "carol", winner.schema.definition)
            .await?
            .created
    );
    assert!(registry.register(LAB, "bob", schema("next", 1)).await?.created);
    assert_eq!(ids(&store, LAB).await.len(), 3);
    Ok(())
}

#[tokio::test]
async fn legacy_json_registrations_replay_and_keep_the_cap_under_concurrent_writes() -> anyhow::Result<()> {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let registry = &store.board_schemas;
    registry.list(STUDIO).await?;
    let fixture = schema("fixture", 1);
    for version in 1..500u32 {
        let record = json!({
            "definition": {
                "name": fixture.name,
                "version": version,
                "description": fixture.description,
                "schema": fixture.schema,
            },
            "actor": "alice",
            "principal": {"person": "alice"},
            "profile": {"name": "Alice"},
            "at_ms": 1_700_000_000_000u64 + u64::from(version),
        });
        js.publish(STUDIO_SUBJECT, serde_json::to_vec(&record)?.into())
            .await?
            .await?;
    }

    let legacy = registry.get(STUDIO, "fixture@7").await?;
    assert_eq!(legacy.registered_by.as_deref(), Some("alice"));
    assert!(legacy.registered_principal.is_some());
    assert_eq!(
        legacy.registered_profile.as_ref().map(|profile| profile.name.as_str()),
        Some("Alice")
    );
    assert_eq!(legacy.registered_at_ms, Some(1_700_000_000_007));
    assert_eq!(
        legacy.definition,
        NewSchema {
            version: 7,
            ..fixture.clone()
        }
    );
    let repeated = registry
        .register(
            STUDIO,
            "bob",
            NewSchema {
                version: 7,
                ..fixture.clone()
            },
        )
        .await?;
    assert!(!repeated.created);
    assert_eq!(repeated.schema.registered_by.as_deref(), Some("alice"));

    let other_store = Store::open(js.clone()).await?;
    let (left, right) = tokio::join!(
        registry.register(STUDIO, "alice", schema("last-a", 1)),
        other_store.board_schemas.register(STUDIO, "bob", schema("last-b", 1)),
    );
    let (winner, rejected) = match (left, right) {
        (Ok(winner), Err(rejected)) | (Err(rejected), Ok(winner)) => (winner, rejected),
        other => panic!("expected one registration at the remaining slot, got {other:?}"),
    };
    assert!(winner.created);
    assert!(matches!(rejected.downcast_ref(), Some(BoardSchemaError::TooMany)));
    assert_eq!(ids(&store, STUDIO).await.len(), 502);

    let mut stream = js.get_stream(STREAM).await?;
    assert_eq!(stream.info().await?.state.messages, 500);
    let appended = stream.get_last_raw_message_by_subject(STUDIO_SUBJECT).await?;
    assert!(appended.headers.get(TROGON_EVENT_TYPE).is_some());
    Ok(())
}

#[tokio::test]
async fn concurrent_identical_registrations_create_one_version() -> anyhow::Result<()> {
    let server = common::Server::start().await;
    let js = server.jetstream().await;
    let stores = join_all((0..8).map(|_| Store::open(js.clone()))).await;
    let stores = stores.into_iter().collect::<Result<Vec<_>, _>>()?;

    let actors: Vec<_> = (0..stores.len()).map(|index| format!("actor-{index}")).collect();
    let results = join_all(
        stores
            .iter()
            .zip(&actors)
            .map(|(store, actor)| store.board_schemas.register(STUDIO, actor, schema("fixture", 1))),
    )
    .await;
    let results = results.into_iter().collect::<anyhow::Result<Vec<_>>>()?;
    assert_eq!(results.iter().filter(|registration| registration.created).count(), 1);
    let creator = results
        .iter()
        .find(|registration| registration.created)
        .and_then(|registration| registration.schema.registered_by.clone());
    assert!(
        results
            .iter()
            .all(|registration| registration.schema.registered_by == creator),
        "every caller sees the one stored registration"
    );

    let mut stream = js.get_stream(STREAM).await?;
    assert_eq!(stream.info().await?.state.messages, 1);
    Ok(())
}
