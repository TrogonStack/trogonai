use std::sync::Arc;

use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, TerminalCheck, WritePrecondition};
use trogonai_board_threads_proto::schemas::{BoardSchemaEventCase, v1};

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
    schemas: BoardSchemaRegistryOutcome,
}

/// The immutable registrations that determine whether a retry matches an existing version.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoardSchemaRegistryOutcome(Arc<Vec<RegisteredBoardSchema>>);

impl BoardSchemaRegistryOutcome {
    pub fn registration_error(&self, schema: &RegisteredBoardSchema) -> Option<BoardSchemaDecideError> {
        let existing = self.find(&schema.name, schema.version)?;
        Some(if !equivalent(&existing.schema, &schema.schema) {
            BoardSchemaDecideError::ImmutableDefinition
        } else if existing.description != schema.description {
            BoardSchemaDecideError::ImmutableDescription
        } else {
            BoardSchemaDecideError::AlreadyRegistered(Box::new(existing.clone()))
        })
    }

    fn find(&self, name: &str, version: u32) -> Option<&RegisteredBoardSchema> {
        self.0
            .iter()
            .find(|schema| schema.name == name && schema.version == version)
    }
}

impl BoardSchemaRegistry {
    pub fn find(&self, name: &str, version: u32) -> Option<&RegisteredBoardSchema> {
        self.schemas.find(name, version)
    }

    pub fn into_schemas(self) -> Vec<RegisteredBoardSchema> {
        Arc::unwrap_or_clone(self.schemas.0)
    }
}

impl Evolve<v1::BoardSchemaEvent> for BoardSchemaRegistry {
    type Error = SchemaEvolveError;

    fn evolve(mut self, event: &v1::BoardSchemaEvent) -> Result<Self, Self::Error> {
        match event.event.as_ref() {
            Some(BoardSchemaEventCase::Registered(event)) => {
                Arc::make_mut(&mut self.schemas.0).push(board_schema_from_proto(event)?)
            }
            None => return Err(SchemaEvolveError::Invalid("board schema event")),
        }
        Ok(self)
    }
}

impl Terminal for BoardSchemaRegistry {
    type Outcome = BoardSchemaRegistryOutcome;

    fn terminal_outcome(state: TerminalCheck<Self>) -> Option<Self::Outcome> {
        (state.schemas.0.len() >= MAX_BOARD_SCHEMAS).then(|| state.schemas.clone())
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

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let schema = &command.schema;
        if let Some(error) = state.schemas.registration_error(schema) {
            return Err(error);
        }
        Ok(Decision::event(board_schema_registered(schema)))
    }
}
