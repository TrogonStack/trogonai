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
    schemas: Vec<RegisteredBoardSchema>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoardSchemaRegistryTerminalReason {
    AtCapacity,
}

fn check_retry(
    existing: &RegisteredBoardSchema,
    proposed: &RegisteredBoardSchema,
) -> Result<(), BoardSchemaDecideError> {
    if !equivalent(&existing.schema, &proposed.schema) {
        return Err(BoardSchemaDecideError::ImmutableDefinition);
    }
    if existing.description != proposed.description {
        return Err(BoardSchemaDecideError::ImmutableDescription);
    }
    Ok(())
}

impl BoardSchemaRegistry {
    pub fn into_schema(self, name: &str, version: u32) -> Option<RegisteredBoardSchema> {
        self.schemas
            .into_iter()
            .find(|schema| schema.name == name && schema.version == version)
    }

    pub fn into_registration(
        self,
        proposed: &RegisteredBoardSchema,
    ) -> Result<Option<RegisteredBoardSchema>, BoardSchemaDecideError> {
        let Some(existing) = self.into_schema(&proposed.name, proposed.version) else {
            return Ok(None);
        };
        check_retry(&existing, proposed)?;
        Ok(Some(existing))
    }

    pub fn into_schemas(self) -> Vec<RegisteredBoardSchema> {
        self.schemas
    }
}

impl Evolve<v1::BoardSchemaEvent> for BoardSchemaRegistry {
    type Error = SchemaEvolveError;

    fn evolve(self, event: &v1::BoardSchemaEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        match event.event.as_ref() {
            Some(BoardSchemaEventCase::Registered(event)) => state.schemas.push(board_schema_from_proto(event)?),
            None => return Err(SchemaEvolveError::Invalid("board schema event")),
        }
        Ok(state)
    }
}

impl Terminal for BoardSchemaRegistry {
    type Reason = BoardSchemaRegistryTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        (state.schemas.len() >= MAX_BOARD_SCHEMAS).then_some(BoardSchemaRegistryTerminalReason::AtCapacity)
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
        if let Some(existing) = state
            .schemas
            .iter()
            .find(|existing| existing.name == schema.name && existing.version == schema.version)
        {
            check_retry(existing, schema)?;
            return Err(BoardSchemaDecideError::AlreadyRegistered(Box::new(existing.clone())));
        }
        Ok(Decision::event(board_schema_registered(schema)))
    }
}
