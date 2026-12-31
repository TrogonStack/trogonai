use buffa::MessageField;
use trogon_decider::{Decider, Decision, WritePrecondition};
use trogonai_key_custody_proto::key_custody::v1alpha1 as pb;

use crate::event_codec::KeyBackendEvent;
use crate::state::KeyCustodyState;

use super::{KeyCustodyDecideError, backend_id_message, required_backend_id};

/// Binds a new opaque KeyRef to the registration. The locator is validated for
/// shape here but deliberately not persisted: it belongs to service-private
/// binding state and the owner's read-back, never the event stream.
#[derive(Clone, Debug)]
pub struct BindExternalKeyCommand {
    key_backend_id: String,
    key_ref: String,
    purpose: String,
    locator: pb::ProviderKeyLocator,
    required_capabilities: Vec<pb::KeyCapability>,
    validation: pb::KeyBindingValidationRef,
}

impl BindExternalKeyCommand {
    pub fn new(
        key_backend_id: impl Into<String>,
        key_ref: impl Into<String>,
        purpose: impl Into<String>,
        locator: pb::ProviderKeyLocator,
        required_capabilities: Vec<pb::KeyCapability>,
        validation: pb::KeyBindingValidationRef,
    ) -> Result<Self, KeyCustodyDecideError> {
        let key_backend_id = key_backend_id.into();
        let key_ref = key_ref.into();
        let purpose = purpose.into();
        if key_backend_id.is_empty() {
            return Err(KeyCustodyDecideError::Invalid("key_backend_id"));
        }
        if key_ref.is_empty() {
            return Err(KeyCustodyDecideError::Invalid("key_ref"));
        }
        if purpose.is_empty() {
            return Err(KeyCustodyDecideError::Invalid("purpose"));
        }
        Ok(Self {
            key_backend_id,
            key_ref,
            purpose,
            locator,
            required_capabilities,
            validation,
        })
    }
}

impl Decider for BindExternalKeyCommand {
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
        if registration.tenant().is_none() {
            return Err(KeyCustodyDecideError::PlatformOwnedBindingUnsupported);
        }
        if state.binding(&command.key_ref).is_some() {
            return Err(KeyCustodyDecideError::KeyRefAlreadyBound);
        }
        if command.locator.provider.is_none() {
            return Err(KeyCustodyDecideError::Invalid("locator.provider"));
        }
        if command.validation.validation_id.is_empty() {
            return Err(KeyCustodyDecideError::Invalid("validation"));
        }
        if command.required_capabilities.is_empty() {
            return Err(KeyCustodyDecideError::Invalid("required_capabilities"));
        }
        if command.required_capabilities.contains(&pb::KeyCapability::Unspecified) {
            return Err(KeyCustodyDecideError::Invalid("required_capabilities"));
        }
        let bound = pb::ExternalKeyBound {
            key_backend_id: backend_id_message(command.key_backend_id.clone()),
            key_ref: MessageField::some(pb::KeyRef {
                value: command.key_ref.clone(),
            }),
            purpose: MessageField::some(pb::KeyPurpose {
                value: command.purpose.clone(),
            }),
            required_capabilities: command.required_capabilities.iter().copied().map(Into::into).collect(),
            validation: MessageField::some(command.validation.clone()),
        };
        Ok(Decision::event(KeyBackendEvent::from_event(
            pb::key_backend_event::Event::ExternalKeyBound(Box::new(bound)),
        )))
    }
}

pub fn command_from_proto(command: &pb::BindExternalKey) -> Result<BindExternalKeyCommand, KeyCustodyDecideError> {
    let key_backend_id = required_backend_id(&command.key_backend_id)?;
    let key_ref = command
        .key_ref
        .as_option()
        .ok_or(KeyCustodyDecideError::Invalid("key_ref"))?
        .value
        .clone();
    let purpose = command
        .purpose
        .as_option()
        .ok_or(KeyCustodyDecideError::Invalid("purpose"))?
        .value
        .clone();
    let locator = command
        .locator
        .as_option()
        .cloned()
        .ok_or(KeyCustodyDecideError::Invalid("locator"))?;
    let validation = command
        .validation
        .as_option()
        .cloned()
        .ok_or(KeyCustodyDecideError::Invalid("validation"))?;
    let mut required_capabilities = Vec::with_capacity(command.required_capabilities.len());
    for capability in &command.required_capabilities {
        match capability.as_known() {
            Some(pb::KeyCapability::EnvelopeWrapping) => {
                required_capabilities.push(pb::KeyCapability::EnvelopeWrapping);
            }
            Some(pb::KeyCapability::JwsSigning) => {
                required_capabilities.push(pb::KeyCapability::JwsSigning);
            }
            _ => {
                return Err(KeyCustodyDecideError::Invalid("required_capabilities"));
            }
        }
    }
    BindExternalKeyCommand::new(
        key_backend_id,
        key_ref,
        purpose,
        locator,
        required_capabilities,
        validation,
    )
}
