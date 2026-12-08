//! Decoders for registry records written as JSON before the registries moved
//! onto the decider runtime. Those records carry no event type header.

use std::num::NonZeroU64;

use serde::Deserialize;
use serde_json::Value;
use trogonai_proto::board::schemas::v1;

use super::{
    proto::{board_schema_registered, version_registered},
    registered::RegisteredBoardSchema,
};
use crate::board::Principal;
use crate::thread::ActorProfile;

/// The JSON record of one named schema version.
#[derive(Debug, Deserialize)]
pub struct LegacySchemaVersion {
    version: NonZeroU64,
    definition: Value,
}

impl LegacySchemaVersion {
    pub fn decode(payload: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(payload)
    }

    pub fn into_event(self) -> v1::SchemaEvent {
        version_registered(self.version.get(), &self.definition)
    }
}

#[derive(Debug, Deserialize)]
struct LegacyDefinition {
    name: String,
    version: u32,
    description: Option<String>,
    schema: Value,
}

/// The JSON record of one board schema registration.
#[derive(Debug, Deserialize)]
pub struct LegacyBoardSchema {
    definition: LegacyDefinition,
    actor: String,
    #[serde(default)]
    principal: Option<Principal>,
    #[serde(default)]
    profile: Option<ActorProfile>,
    at_ms: u64,
}

impl LegacyBoardSchema {
    pub fn decode(payload: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(payload)
    }

    pub fn into_event(self) -> v1::BoardSchemaEvent {
        board_schema_registered(&RegisteredBoardSchema {
            name: self.definition.name,
            version: self.definition.version,
            description: self.definition.description,
            schema: self.definition.schema,
            actor: self.actor,
            principal: self.principal,
            profile: self.profile,
            at_ms: self.at_ms,
        })
    }
}
