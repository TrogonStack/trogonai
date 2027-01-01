use trogon_decider::{Decider, Decision, WritePrecondition};
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

use crate::event_codec::KeyBackendEvent;
use crate::state::KeyCustodyState;

use super::{KeyCustodyDecideError, backend_id_message, required_backend_id};

/// Retires a registration permanently.
#[derive(Clone, Debug)]
pub struct RetireKeyBackendCommand {
    key_backend_id: String,
}

impl RetireKeyBackendCommand {
    pub fn new(key_backend_id: impl Into<String>) -> Result<Self, KeyCustodyDecideError> {
        let key_backend_id = key_backend_id.into();
        if key_backend_id.is_empty() {
            return Err(KeyCustodyDecideError::Invalid("key_backend_id"));
        }
        Ok(Self { key_backend_id })
    }
}

impl Decider for RetireKeyBackendCommand {
    type StreamId = str;
    type State = KeyCustodyState;
    type Event = KeyBackendEvent;
    type DecideError = KeyCustodyDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.key_backend_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let registration = state.registration().ok_or(KeyCustodyDecideError::NotFound)?;
        if registration.lifecycle == pb::KeyBackendLifecycle::Retired {
            return Err(KeyCustodyDecideError::Retired);
        }
        let retired = pb::KeyBackendRetired {
            key_backend_id: backend_id_message(command.key_backend_id.clone()),
        };
        Ok(Decision::event(KeyBackendEvent::from_event(
            pb::key_backend_event::Event::Retired(Box::new(retired)),
        )))
    }
}

pub fn command_from_proto(command: &pb::RetireKeyBackend) -> Result<RetireKeyBackendCommand, KeyCustodyDecideError> {
    RetireKeyBackendCommand::new(required_backend_id(&command.key_backend_id)?)
}
