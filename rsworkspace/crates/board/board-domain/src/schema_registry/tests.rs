use std::num::NonZeroU64;

use serde_json::{Value, json};
use trogon_decider::Evolve;
use trogon_decider_testing::{TestCase, terminal_reason};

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
    super::proto::board_schema_registered(schema)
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
    let mut registry = BoardSchemaRegistry::default();
    for event in &full {
        assert!(terminal_reason(&registry).is_none());
        registry = registry.evolve(event).unwrap();
    }
    assert_eq!(
        terminal_reason(&registry),
        Some(BoardSchemaRegistryTerminalReason::AtCapacity)
    );
    let existing = board_schema("fixture", 1, json!(true));
    let conflicting = board_schema("fixture", 1, json!(false));
    let new = board_schema("another", 1, json!(true));
    assert_eq!(
        registry.clone().into_registration(&existing),
        Ok(Some(existing.clone()))
    );
    assert_eq!(
        registry.clone().into_registration(&conflicting),
        Err(BoardSchemaDecideError::ImmutableDefinition)
    );
    assert_eq!(registry.into_registration(&new), Ok(None));
    for schema in [existing, conflicting, new] {
        TestCase::<RegisterBoardSchema>::new()
            .given(full.clone())
            .when(register(schema))
            .then_terminal(BoardSchemaRegistryTerminalReason::AtCapacity);
    }
}
