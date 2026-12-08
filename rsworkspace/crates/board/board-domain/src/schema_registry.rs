//! Registries of JSON Schema definitions for structured blocks: the version
//! history of a named schema, and the data schemas each board registers.

use thiserror::Error;

mod board_registry;
mod constants;
mod equivalence;
mod legacy;
mod proto;
mod registered;
#[cfg(test)]
mod tests;
mod versions;

pub use board_registry::{BoardSchemaRegistry, RegisterBoardSchema};
pub use constants::MAX_BOARD_SCHEMAS;
pub use equivalence::equivalent;
pub use legacy::{LegacyBoardSchema, LegacySchemaVersion};
pub use registered::RegisteredBoardSchema;
pub use trogonai_proto::board::schemas::v1;
pub use versions::{RegisterSchemaVersion, SchemaVersions};

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum SchemaEvolveError {
    #[error("schema event field {0} is invalid")]
    Invalid(&'static str),
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum SchemaDecideError {
    #[error("schema version is already registered with this definition")]
    AlreadyRegistered,
    #[error("schema version already has a different definition")]
    DefinitionConflict,
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum BoardSchemaDecideError {
    #[error("schema version is already registered")]
    AlreadyRegistered(Box<RegisteredBoardSchema>),
    #[error("schema version is registered with another definition")]
    ImmutableDefinition,
    #[error("schema version is registered with another description")]
    ImmutableDescription,
    #[error("a board can register up to {MAX_BOARD_SCHEMAS} schema versions")]
    TooMany,
}
