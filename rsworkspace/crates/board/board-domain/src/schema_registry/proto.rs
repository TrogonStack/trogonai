//! Conversions between schema registry values and their stored protobuf form.

use buffa::MessageField;
use serde_json::Value;
use trogonai_board_threads_proto::schemas::{BoardSchemaEventCase, SchemaEventCase, v1};

use super::{SchemaEvolveError, registered::RegisteredBoardSchema};
use crate::principal_proto::{principal_from_proto, principal_to_proto};

pub(super) fn version_registered(version: u64, definition: &Value) -> v1::SchemaEvent {
    v1::SchemaEvent {
        event: Some(SchemaEventCase::VersionRegistered(Box::new(
            v1::SchemaVersionRegistered {
                version,
                definition_json: definition.to_string(),
            },
        ))),
    }
}

pub(super) fn definition_from_proto(value: &v1::SchemaVersionRegistered) -> Result<Value, SchemaEvolveError> {
    serde_json::from_str(&value.definition_json).map_err(|_| SchemaEvolveError::Invalid("definition"))
}

pub(super) fn board_schema_registered(value: &RegisteredBoardSchema) -> v1::BoardSchemaEvent {
    v1::BoardSchemaEvent {
        event: Some(BoardSchemaEventCase::Registered(Box::new(v1::BoardSchemaRegistered {
            name: value.name.clone(),
            version: value.version,
            description: value.description.clone(),
            schema_json: value.schema.to_string(),
            actor: value.actor.clone(),
            principal: value.principal.as_ref().map_or_else(MessageField::none, |principal| {
                MessageField::some(principal_to_proto(principal))
            }),
            profile: value
                .profile
                .clone()
                .map_or_else(MessageField::none, MessageField::some),
            at_ms: value.at_ms,
        }))),
    }
}

pub(super) fn board_schema_from_proto(
    value: &v1::BoardSchemaRegistered,
) -> Result<RegisteredBoardSchema, SchemaEvolveError> {
    Ok(RegisteredBoardSchema {
        name: value.name.clone(),
        version: value.version,
        description: value.description.clone(),
        schema: serde_json::from_str(&value.schema_json).map_err(|_| SchemaEvolveError::Invalid("schema"))?,
        actor: value.actor.clone(),
        principal: value
            .principal
            .as_option()
            .map(|principal| principal_from_proto(principal).ok_or(SchemaEvolveError::Invalid("principal")))
            .transpose()?,
        profile: value.profile.as_option().cloned(),
        at_ms: value.at_ms,
    })
}
