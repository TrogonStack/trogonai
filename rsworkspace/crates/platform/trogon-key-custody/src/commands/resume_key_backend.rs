use buffa::MessageField;
use trogon_decider::{Decider, Decision, WritePrecondition};
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

use crate::event_codec::KeyBackendEvent;
use crate::state::KeyCustodyState;

use super::{KeyCustodyDecideError, backend_id_message, required_backend_id, required_validation};

/// Resumes a paused registration. A connected observation restores admission;
/// a failed observation records health and leaves the registration paused.
#[derive(Clone, Debug)]
pub struct ResumeKeyBackendCommand {
    key_backend_id: String,
    validation: pb::KeyBackendValidation,
}

impl ResumeKeyBackendCommand {
    pub fn new(
        key_backend_id: impl Into<String>,
        validation: pb::KeyBackendValidation,
    ) -> Result<Self, KeyCustodyDecideError> {
        let key_backend_id = key_backend_id.into();
        if key_backend_id.is_empty() {
            return Err(KeyCustodyDecideError::Invalid("key_backend_id"));
        }
        Ok(Self {
            key_backend_id,
            validation,
        })
    }
}

impl Decider for ResumeKeyBackendCommand {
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
        match registration.lifecycle {
            pb::KeyBackendLifecycle::Retired => return Err(KeyCustodyDecideError::Retired),
            pb::KeyBackendLifecycle::Active => {}
            _ => return Err(KeyCustodyDecideError::NotActive),
        }
        if registration.admission != pb::KeyBackendAdmission::Paused {
            return Err(KeyCustodyDecideError::NotPaused);
        }
        required_validation(&command.validation, registration.revision.value)?;
        let observation = command
            .validation
            .observation
            .as_option()
            .ok_or(KeyCustodyDecideError::Invalid("validation.observation"))?;
        let key_backend_id = backend_id_message(command.key_backend_id.clone());
        let validation = MessageField::some(command.validation.clone());
        let event = match observation.status {
            Some(pb::key_backend_health::Status::Connected(_)) => {
                pb::key_backend_event::Event::Resumed(Box::new(pb::KeyBackendResumed {
                    key_backend_id,
                    validation,
                }))
            }
            Some(pb::key_backend_health::Status::Failed(_)) => {
                pb::key_backend_event::Event::ValidationFailed(Box::new(pb::KeyBackendValidationFailed {
                    key_backend_id,
                    validation,
                }))
            }
            _ => return Err(KeyCustodyDecideError::Invalid("validation.observation")),
        };
        Ok(Decision::event(KeyBackendEvent::from_event(event)))
    }
}

pub fn command_from_proto(command: &pb::ResumeKeyBackend) -> Result<ResumeKeyBackendCommand, KeyCustodyDecideError> {
    let key_backend_id = required_backend_id(&command.key_backend_id)?;
    let validation = command
        .validation
        .as_option()
        .cloned()
        .ok_or(KeyCustodyDecideError::Invalid("validation"))?;
    ResumeKeyBackendCommand::new(key_backend_id, validation)
}
