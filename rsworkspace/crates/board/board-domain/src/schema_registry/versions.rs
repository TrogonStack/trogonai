use std::{collections::BTreeMap, num::NonZeroU64};

use serde_json::Value;
use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, TerminalCheck, WritePrecondition};
use trogonai_board_threads_proto::schemas::{SchemaEventCase, v1};

use super::{
    SchemaDecideError, SchemaEvolveError,
    proto::{definition_from_proto, version_registered},
};

/// Registered versions of one named schema, folded from its subject.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SchemaVersions {
    versions: BTreeMap<u64, Value>,
}

impl SchemaVersions {
    pub fn get(&self, version: NonZeroU64) -> Option<&Value> {
        self.versions.get(&version.get())
    }
}

impl Evolve<v1::SchemaEvent> for SchemaVersions {
    type Error = SchemaEvolveError;

    fn evolve(self, event: &v1::SchemaEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        match event.event.as_ref() {
            Some(SchemaEventCase::VersionRegistered(event)) => {
                let definition = definition_from_proto(event)?;
                // The first registration of a version is the one that stands.
                state.versions.entry(event.version).or_insert(definition);
            }
            None => return Err(SchemaEvolveError::Invalid("schema event")),
        }
        Ok(state)
    }
}

impl Terminal for SchemaVersions {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}

/// Registers one immutable version of a named schema. `subject` is the schema name stream.
#[derive(Clone, Debug)]
pub struct RegisterSchemaVersion {
    pub subject: String,
    pub version: NonZeroU64,
    pub definition: Value,
}

impl Decider for RegisterSchemaVersion {
    type StreamId = str;
    type State = SchemaVersions;
    type Event = v1::SchemaEvent;
    type DecideError = SchemaDecideError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.subject
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        match state.get(command.version) {
            Some(existing) if *existing == command.definition => Err(SchemaDecideError::AlreadyRegistered),
            Some(_) => Err(SchemaDecideError::DefinitionConflict),
            None => Ok(Decision::event(version_registered(
                command.version.get(),
                &command.definition,
            ))),
        }
    }
}
