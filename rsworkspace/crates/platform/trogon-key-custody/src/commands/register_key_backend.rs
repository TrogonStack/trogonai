use buffa::MessageField;
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

use crate::event_codec::KeyBackendEvent;
use crate::state::KeyCustodyState;

use super::{KeyCustodyDecideError, KeyCustodyInputError, backend_id_message, required_backend_id};

/// Registers a new backend. Dispatch has already authenticated the owner and
/// authorized the configuration; the decider enforces stream genesis.
#[derive(Clone, Debug)]
pub struct RegisterKeyBackendCommand {
    key_backend_id: String,
    configuration: pb::KeyBackendConfiguration,
}

impl RegisterKeyBackendCommand {
    pub fn new(
        key_backend_id: impl Into<String>,
        configuration: pb::KeyBackendConfiguration,
    ) -> Result<Self, KeyCustodyInputError> {
        let key_backend_id = key_backend_id.into();
        if key_backend_id.is_empty() {
            return Err(KeyCustodyInputError("key_backend_id"));
        }
        if configuration
            .owner
            .as_option()
            .is_none_or(|owner| owner.owner.is_none())
        {
            return Err(KeyCustodyInputError("configuration.owner"));
        }
        if configuration
            .access
            .as_option()
            .is_none_or(|access| access.provider.is_none())
        {
            return Err(KeyCustodyInputError("configuration.access"));
        }
        Ok(Self {
            key_backend_id,
            configuration,
        })
    }
}

impl Decider for RegisterKeyBackendCommand {
    type StreamId = str;
    type State = KeyCustodyState;
    type Event = KeyBackendEvent;
    type DecideError = KeyCustodyDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.key_backend_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.is_registered() {
            return Err(KeyCustodyDecideError::AlreadyExists);
        }
        let registered = pb::KeyBackendRegistered {
            key_backend_id: backend_id_message(command.key_backend_id.clone()),
            configuration: MessageField::some(command.configuration.clone()),
        };
        Ok(Decision::event(KeyBackendEvent::from_event(
            pb::key_backend_event::Event::Registered(Box::new(registered)),
        )))
    }
}

pub fn command_from_proto(command: &pb::RegisterKeyBackend) -> Result<RegisterKeyBackendCommand, KeyCustodyInputError> {
    let key_backend_id = required_backend_id(&command.key_backend_id)?;
    let configuration = command
        .configuration
        .as_option()
        .cloned()
        .ok_or(KeyCustodyInputError("configuration"))?;
    RegisterKeyBackendCommand::new(key_backend_id, configuration)
}
