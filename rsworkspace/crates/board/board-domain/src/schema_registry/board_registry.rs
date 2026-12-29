use trogon_decider::{Decider, DeciderState, Decision, Evolve, WritePrecondition};
use trogonai_proto::board::schemas::{BoardSchemaEventCase, v1};

use super::{
    BoardSchemaDecideError, SchemaEvolveError,
    constants::MAX_BOARD_SCHEMAS,
    equivalence::equivalent,
    proto::{board_schema_from_proto, board_schema_registered},
    registered::RegisteredBoardSchema,
};

/// The data schemas one board registered, in registration order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoardSchemaRegistry {
    schemas: Vec<RegisteredBoardSchema>,
}

impl BoardSchemaRegistry {
    pub fn find(&self, name: &str, version: u32) -> Option<&RegisteredBoardSchema> {
        self.schemas
            .iter()
            .find(|schema| schema.name == name && schema.version == version)
    }

    pub fn into_schemas(self) -> Vec<RegisteredBoardSchema> {
        self.schemas
    }
}

impl Evolve<v1::BoardSchemaEvent> for BoardSchemaRegistry {
    type Error = SchemaEvolveError;

    fn evolve(mut self, event: &v1::BoardSchemaEvent) -> Result<Self, Self::Error> {
        match event.event.as_ref() {
            Some(BoardSchemaEventCase::Registered(event)) => self.schemas.push(board_schema_from_proto(event)?),
            None => return Err(SchemaEvolveError::Invalid("board schema event")),
        }
        Ok(self)
    }
}

impl DeciderState<v1::BoardSchemaEvent> for BoardSchemaRegistry {
    fn is_terminal(&self) -> bool {
        self.schemas.len() >= MAX_BOARD_SCHEMAS
    }
}

/// Registers one immutable board schema version. `subject` is the board registry stream.
#[derive(Clone, Debug)]
pub struct RegisterBoardSchema {
    pub subject: String,
    pub schema: RegisteredBoardSchema,
}

impl Decider for RegisterBoardSchema {
    type StreamId = str;
    type State = BoardSchemaRegistry;
    type Event = v1::BoardSchemaEvent;
    type DecideError = BoardSchemaDecideError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.subject
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let schema = &command.schema;
        if let Some(existing) = state.find(&schema.name, schema.version) {
            if !equivalent(&existing.schema, &schema.schema) {
                return Err(BoardSchemaDecideError::ImmutableDefinition);
            }
            if existing.description != schema.description {
                return Err(BoardSchemaDecideError::ImmutableDescription);
            }
            return Err(BoardSchemaDecideError::AlreadyRegistered(Box::new(existing.clone())));
        }
        if state.schemas.len() >= MAX_BOARD_SCHEMAS {
            return Err(BoardSchemaDecideError::TooMany);
        }
        Ok(Decision::event(board_schema_registered(schema)))
    }
}
