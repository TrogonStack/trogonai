use buffa::MessageField;
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

use crate::event_codec::KeyBackendEvent;
use crate::state::KeyCustodyState;

use super::{BackendValidation, KeyCustodyDecideError, KeyCustodyInputError, backend_id_message, required_backend_id};

/// Resumes a paused registration. A connected observation restores admission;
/// a failed observation records health and leaves the registration paused.
#[derive(Clone, Debug)]
pub struct ResumeKeyBackendCommand {
    key_backend_id: String,
    validation: BackendValidation,
}

impl ResumeKeyBackendCommand {
    pub fn new(
        key_backend_id: impl Into<String>,
        validation: pb::KeyBackendValidation,
    ) -> Result<Self, KeyCustodyInputError> {
        let key_backend_id = key_backend_id.into();
        if key_backend_id.is_empty() {
            return Err(KeyCustodyInputError("key_backend_id"));
        }
        Ok(Self {
            key_backend_id,
            validation: validation.try_into()?,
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

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let registration = state.registration().ok_or(KeyCustodyDecideError::NotFound)?;
        if registration.lifecycle != pb::KeyBackendLifecycle::Active {
            return Err(KeyCustodyDecideError::NotActive);
        }
        if registration.admission != pb::KeyBackendAdmission::Paused {
            return Err(KeyCustodyDecideError::NotPaused);
        }
        command.validation.require_revision(registration.revision.value)?;
        let key_backend_id = backend_id_message(command.key_backend_id.clone());
        let event = match &command.validation {
            BackendValidation::Connected(validation) => {
                pb::key_backend_event::Event::Resumed(Box::new(pb::KeyBackendResumed {
                    key_backend_id,
                    validation: MessageField::some(validation.clone()),
                }))
            }
            BackendValidation::Failed(validation) => {
                pb::key_backend_event::Event::ValidationFailed(Box::new(pb::KeyBackendValidationFailed {
                    key_backend_id,
                    validation: MessageField::some(validation.clone()),
                }))
            }
        };
        Ok(Decision::event(KeyBackendEvent::from_event(event)))
    }
}

pub fn command_from_proto(command: &pb::ResumeKeyBackend) -> Result<ResumeKeyBackendCommand, KeyCustodyInputError> {
    let key_backend_id = required_backend_id(&command.key_backend_id)?;
    let validation = command
        .validation
        .as_option()
        .cloned()
        .ok_or(KeyCustodyInputError("validation"))?;
    ResumeKeyBackendCommand::new(key_backend_id, validation)
}
