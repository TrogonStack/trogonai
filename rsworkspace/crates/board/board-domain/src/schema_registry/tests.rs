use std::num::NonZeroU64;

use serde_json::{Value, json};
use trogon_decider::testing::TestCase;
use trogon_decider_runtime::{EventData, EventDecode, EventEncode, EventType};

use super::*;
use crate::board::Principal;

fn version(number: u64, definition: Value) -> RegisterSchemaVersion {
    RegisterSchemaVersion {
        subject: "trogonai.board.v1.schemas.score".to_owned(),
        version: NonZeroU64::new(number).unwrap(),
        definition,
    }
}

fn board_schema(name: &str, number: u32, schema: Value) -> RegisteredBoardSchema {
    RegisteredBoardSchema {
        name: name.to_owned(),
        version: number,
        description: Some("A fixture.".to_owned()),
        schema,
        actor: "alice".to_owned(),
        principal: Some(Principal::Person("alice".to_owned().try_into().unwrap())),
        profile: None,
        at_ms: 7,
    }
}

fn register(schema: RegisteredBoardSchema) -> RegisterBoardSchema {
    RegisterBoardSchema {
        subject: "trogonai.board.v1.scoped_schemas.board".to_owned(),
        schema,
    }
}

fn registered(schema: &RegisteredBoardSchema) -> v1::BoardSchemaEvent {
    LegacyBoardSchema::decode(
        &serde_json::to_vec(&json!({
            "definition": {
                "name": schema.name,
                "version": schema.version,
                "description": schema.description,
                "schema": schema.schema,
            },
            "actor": schema.actor,
            "principal": schema.principal,
            "at_ms": schema.at_ms,
        }))
        .unwrap(),
    )
    .unwrap()
    .into_event()
}

#[test]
fn schema_version_registers_once_and_is_immutable() {
    let first = version(1, json!({"type": "integer"}));
    TestCase::<RegisterSchemaVersion>::new()
        .given_no_history()
        .when(first.clone())
        .then([proto::version_registered(1, &json!({"type": "integer"}))]);
    TestCase::<RegisterSchemaVersion>::new()
        .given([proto::version_registered(1, &json!({"type": "integer"}))])
        .when(first)
        .then_error(SchemaDecideError::AlreadyRegistered);
    TestCase::<RegisterSchemaVersion>::new()
        .given([proto::version_registered(1, &json!({"type": "integer"}))])
        .when(version(1, json!({"type": "string"})))
        .then_error(SchemaDecideError::DefinitionConflict);
    TestCase::<RegisterSchemaVersion>::new()
        .given([proto::version_registered(1, &json!({"type": "integer"}))])
        .when(version(2, json!({"type": "string"})))
        .then([proto::version_registered(2, &json!({"type": "string"}))]);
}

#[test]
fn board_schema_versions_are_immutable_and_capped() {
    let schema = board_schema("fixture", 1, json!({"type": "object", "maximum": 1}));
    TestCase::<RegisterBoardSchema>::new()
        .given_no_history()
        .when(register(schema.clone()))
        .then([registered(&schema)]);
    let equivalent = board_schema("fixture", 1, json!({"maximum": 1.0, "type": "object"}));
    TestCase::<RegisterBoardSchema>::new()
        .given([registered(&schema)])
        .when(register(equivalent))
        .then_error(BoardSchemaDecideError::AlreadyRegistered(Box::new(schema.clone())));
    TestCase::<RegisterBoardSchema>::new()
        .given([registered(&schema)])
        .when(register(board_schema("fixture", 1, json!({"type": "string"}))))
        .then_error(BoardSchemaDecideError::ImmutableDefinition);
    let described = RegisteredBoardSchema {
        description: None,
        ..schema.clone()
    };
    TestCase::<RegisterBoardSchema>::new()
        .given([registered(&schema)])
        .when(register(described))
        .then_error(BoardSchemaDecideError::ImmutableDescription);
    let full: Vec<_> = (1..=u32::try_from(MAX_BOARD_SCHEMAS).unwrap())
        .map(|number| registered(&board_schema("fixture", number, json!(true))))
        .collect();
    TestCase::<RegisterBoardSchema>::new()
        .given(full)
        .when(register(board_schema("another", 1, json!(true))))
        .then_error(BoardSchemaDecideError::TooMany);
}

#[test]
fn legacy_json_records_decode_into_protobuf_events_that_round_trip() {
    let version = LegacySchemaVersion::decode(br#"{"version":3,"definition":{"type":"integer"}}"#)
        .unwrap()
        .into_event();
    let state = trogon_decider::Evolve::evolve(SchemaVersions::default(), &version).unwrap();
    assert_eq!(
        state.get(NonZeroU64::new(3).unwrap()),
        Some(&json!({"type": "integer"}))
    );
    let decoded = v1::SchemaEvent::decode(EventData::new(
        version.event_type().unwrap(),
        &version.encode().unwrap(),
    ))
    .unwrap()
    .into_decoded()
    .unwrap();
    assert_eq!(decoded, version);

    let record = br#"{"definition":{"name":"fixture","version":2,"description":null,"schema":{"type":"string"}},"actor":"bob","principal":{"workload":"ci"},"profile":{"name":"CI"},"at_ms":42}"#;
    let event = LegacyBoardSchema::decode(record).unwrap().into_event();
    let state = trogon_decider::Evolve::evolve(BoardSchemaRegistry::default(), &event).unwrap();
    let stored = state.find("fixture", 2).unwrap();
    assert_eq!(stored.description, None);
    assert_eq!(stored.actor, "bob");
    assert_eq!(
        stored.principal,
        Some(Principal::Workload("ci".to_owned().try_into().unwrap()))
    );
    assert_eq!(stored.profile.as_ref().map(|profile| profile.name.as_str()), Some("CI"));
    assert_eq!(stored.at_ms, 42);
    let decoded = v1::BoardSchemaEvent::decode(EventData::new(event.event_type().unwrap(), &event.encode().unwrap()))
        .unwrap()
        .into_decoded()
        .unwrap();
    assert_eq!(decoded, event);
}
