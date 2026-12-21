#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use board_runtime::{
    Store,
    board_schemas::{NewSchema, SchemaBlockError},
};
use serde_json::{Value, json};

const BOARD: &str = "brd-01jd0000000000000000000000";
const OTHER: &str = "brd-01jd0000000000000000000001";

fn fenced(id: &str, data: &str) -> String {
    format!("~~~json#{id}\n{data}\n~~~")
}

#[tokio::test]
async fn markdown_carries_only_closed_top_level_schema_fences() -> anyhow::Result<()> {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let schemas = &store.board_schemas;
    schemas
        .register(
            BOARD,
            "alice",
            NewSchema {
                name: "rollout".into(),
                version: 1,
                description: None,
                schema: json!({"type":"object","required":["id"],"properties":{"id":{"type":"string"}}}),
            },
        )
        .await?;
    let good = fenced("rollout@1", r#"{"id":"rollout-1"}"#);
    let wrong = fenced("rollout@1", r#"{"id":12}"#);
    let quoted = wrong
        .lines()
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    let list = wrong.replace('\n', "\n  ");
    let code = wrong.replace('\n', "\n    ");
    let four_ticks = "\x60".repeat(4);
    let nested = format!("{four_ticks}markdown\n{wrong}\n{four_ticks}");
    let text = format!("Release notes\n\n{nested}\n\n{quoted}\n\n- {list}\n\n    {code}\n\n{good}\n\n{good}");
    schemas.check_markdown(BOARD, &text).await?;
    let reader = schemas.block_reader(BOARD).await?;
    let blocks = reader.read(&text);
    assert_eq!(blocks.len(), 2);
    for block in blocks {
        assert_eq!(block.schema, "rollout@1");
        assert_eq!(
            serde_json::from_str::<Value>(&block.data_json).unwrap(),
            json!({"id":"rollout-1"})
        );
    }
    assert!(matches!(
        schemas.check_markdown(OTHER, &good).await.unwrap_err().downcast_ref(),
        Some(SchemaBlockError::NotFound),
    ));
    assert!(matches!(
        schemas.check_markdown(BOARD, &wrong).await.unwrap_err().downcast_ref(),
        Some(SchemaBlockError::Mismatch),
    ));

    for bad in [
        fenced("rollout@1", "[]"),
        fenced("rollout@1", "{"),
        fenced("rollout@1", "null"),
    ] {
        assert!(matches!(
            schemas.check_markdown(BOARD, &bad).await.unwrap_err().downcast_ref(),
            Some(SchemaBlockError::InvalidData),
        ));
        assert!(reader.read(&bad).is_empty());
    }
    for bad in [
        good.strip_suffix("~~~").unwrap().to_owned(),
        fenced("Rollout@01", "{}"),
        fenced("", "{}"),
    ] {
        assert!(matches!(
            schemas.check_markdown(BOARD, &bad).await.unwrap_err().downcast_ref(),
            Some(SchemaBlockError::InvalidFence),
        ));
        assert!(reader.read(&bad).is_empty());
    }
    assert!(reader.read(&wrong).is_empty());
    assert!(schemas.block_reader(OTHER).await?.read(&good).is_empty());
    assert_eq!(reader.read(&good.replace('\n', "\r\n")).len(), 1);
    Ok(())
}

#[tokio::test]
async fn values_follow_registered_structural_rules_and_builtin_formats() -> anyhow::Result<()> {
    let server = common::Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let schemas = &store.board_schemas;
    schemas
        .register(
            BOARD,
            "alice",
            NewSchema {
                name: "finding".into(),
                version: 1,
                description: None,
                schema: json!({
                    "$schema": "https://annotation.invalid/custom",
                    "type":"object",
                    "required":["location", "fields"],
                    "additionalProperties": false,
                    "properties":{
                        "location":{"oneOf":[{"type":"integer","minimum":1}, {"type":"string","format":"uri"}]},
                        "fields":{
                            "type":"array",
                            "items": {"type":["string","null"], "minLength":1, "maxLength":3},
                            "minItems":1,
                            "maxItems":4,
                        },
                        "kind":{"enum":[{"name":"rollout","code":42},false]},
                        "time":{"type":"string","format":"time"},
                        "ratio":{"type":"number","multipleOf":0.1},
                        "ip":{"type":"string","format":"ipv4"},
                    },
                }),
            },
        )
        .await?;
    let reader = schemas.block_reader(BOARD).await?;
    for good in [
        fenced(
            "finding@1",
            r#"{"location":1,"fields":[null,"🌏"],"kind":{"code":42.0,"name":"rollout"},"time":"23:59:60+91:99","ip":"019.1.1.000"}"#,
        ),
        fenced(
            "finding@1",
            r#"{"location":"https://example.org/","fields":["yes","ok"]}"#,
        ),
        fenced(
            "git-commit@1",
            &json!({"sha": "a".repeat(40), "title":"chore"}).to_string(),
        ),
        fenced("vercel-deployment@1", r#"{"url":"https://example.org/"}"#),
    ] {
        schemas.check_markdown(BOARD, &good).await?;
        assert_eq!(reader.read(&good).len(), 1);
    }
    for invalid in [
        fenced("finding@1", r#"{"location":1,"fields":[null],"ratio":0.3}"#),
        fenced("finding@1", r#"{"location":0,"fields":[null]}"#),
        fenced(
            "finding@1",
            r#"{"location":1,"fields":[""],"kind":{"code":42,"name":"deploy"}}"#,
        ),
        fenced("finding@1", r#"{"location":1,"fields":[null],"extra":true}"#),
        fenced("finding@1", r#"{"location":1,"fields":[null],"time":"22:59:60"}"#),
        fenced("finding@1", r#"{"location":1,"fields":[null],"ip":"256.1.1.1"}"#),
        fenced(
            "git-commit@1",
            &json!({"sha": "A".repeat(40), "title":"chore"}).to_string(),
        ),
        fenced("vercel-deployment@1", r#"{"url":"http://example.org/"}"#),
    ] {
        assert!(matches!(
            schemas
                .check_markdown(BOARD, &invalid)
                .await
                .unwrap_err()
                .downcast_ref(),
            Some(SchemaBlockError::Mismatch),
        ));
        assert!(reader.read(&invalid).is_empty());
    }
    Ok(())
}
