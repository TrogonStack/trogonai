use buffa::MessageField;
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_proto::platform::key_custody::v1alpha1 as pb;

use crate::event_codec::KeyBackendEvent;
use crate::state::KeyCustodyState;

use super::{KeyCustodyDecideError, backend_id_message, required_backend_id};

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
    ) -> Result<Self, KeyCustodyDecideError> {
        let key_backend_id = key_backend_id.into();
        if key_backend_id.is_empty() {
            return Err(KeyCustodyDecideError::Invalid("key_backend_id"));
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

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.is_registered() {
            return Err(KeyCustodyDecideError::AlreadyExists);
        }
        let owner = command
            .configuration
            .owner
            .as_option()
            .ok_or(KeyCustodyDecideError::Invalid("configuration.owner"))?;
        if owner.owner.is_none() {
            return Err(KeyCustodyDecideError::Invalid("configuration.owner"));
        }
        let access = command
            .configuration
            .access
            .as_option()
            .ok_or(KeyCustodyDecideError::Invalid("configuration.access"))?;
        if access.provider.is_none() {
            return Err(KeyCustodyDecideError::Invalid("configuration.access"));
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

pub fn command_from_proto(
    command: &pb::RegisterKeyBackend,
) -> Result<RegisterKeyBackendCommand, KeyCustodyDecideError> {
    let key_backend_id = required_backend_id(&command.key_backend_id)?;
    let configuration = command
        .configuration
        .as_option()
        .cloned()
        .ok_or(KeyCustodyDecideError::Invalid("configuration"))?;
    RegisterKeyBackendCommand::new(key_backend_id, configuration)
}
