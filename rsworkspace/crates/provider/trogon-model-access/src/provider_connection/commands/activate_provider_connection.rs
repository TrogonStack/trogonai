use buffa::MessageField;
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_proto::model_access::provider_connections::v1alpha1;

use super::domain::{
    ProviderConnectionId, ProviderSubject, ProviderValidationEvidenceError, TrustedProviderValidationReceipt,
    VerifiedProviderValidation,
};
use crate::provider_connection::{RefusedAuthenticationError, executable_authentication};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivateProviderConnection {
    connection_id: ProviderConnectionId,
    validation: VerifiedProviderValidation,
}

// There is deliberately no `TryFrom<v1alpha1::ActivateProviderConnection>`:
// the wire command's `ProviderValidationRef` is only an opaque reference and
// cannot become verified evidence without trusted dispatch.
impl ActivateProviderConnection {
    pub fn from_trusted_validation(
        connection_id: ProviderConnectionId,
        validation: VerifiedProviderValidation,
    ) -> Self {
        Self {
            connection_id,
            validation,
        }
    }

    pub fn from_trusted_receipt(
        connection_id: ProviderConnectionId,
        receipt: TrustedProviderValidationReceipt,
    ) -> Result<Self, ProviderValidationEvidenceError> {
        Ok(Self {
            connection_id,
            validation: VerifiedProviderValidation::from_trusted_receipt(receipt)?,
        })
    }

    pub fn validation(&self) -> &VerifiedProviderValidation {
        &self.validation
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ActivateProviderConnectionError {
    #[error("provider connection has not been registered")]
    NotFound,
    #[error("provider connection is already active")]
    NotPending,
    #[error("command connection id does not match the stream state")]
    ConnectionIdMismatch,
    #[error(transparent)]
    RefusedAuthentication(#[from] RefusedAuthenticationError),
    #[error("validation evidence is for another connection")]
    ValidationConnectionMismatch,
    #[error("validation evidence is for another binding")]
    ValidationBindingMismatch,
    #[error("validation evidence does not match the registered configuration")]
    ValidationConfigurationMismatch,
    #[error("validation evidence does not match the registered binding configuration")]
    ValidationBindingConfigurationMismatch,
    #[error("validation evidence provider subject does not match the registered configuration")]
    ProviderSubjectMismatch,
}

impl Decider for ActivateProviderConnection {
    type StreamId = ProviderConnectionId;
    type State = super::state::ProviderConnectionState;
    type Event = v1alpha1::ProviderConnectionEvent;
    type DecideError = ActivateProviderConnectionError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.connection_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let (registered, connection) = state.registered().ok_or(ActivateProviderConnectionError::NotFound)?;
        let state_id = &registered.id;
        if state_id != &command.connection_id {
            return Err(ActivateProviderConnectionError::ConnectionIdMismatch);
        }

        let pending = registered
            .pending
            .as_ref()
            .ok_or(ActivateProviderConnectionError::NotPending)?;
        // No evidence can activate a binding that no driver executes.
        executable_authentication(
            connection
                .bindings
                .first()
                .and_then(|binding| binding.binding.as_option())
                .and_then(|binding| binding.configuration.as_option()),
        )?;

        let evidence = command.validation.evidence();
        if evidence.connection_id != command.connection_id {
            return Err(ActivateProviderConnectionError::ValidationConnectionMismatch);
        }
        if evidence.binding_id != pending.id {
            return Err(ActivateProviderConnectionError::ValidationBindingMismatch);
        }

        if evidence.configuration_digest != pending.configuration_digest {
            return Err(ActivateProviderConnectionError::ValidationConfigurationMismatch);
        }
        if evidence.binding_configuration_digest != pending.binding_digest {
            return Err(ActivateProviderConnectionError::ValidationBindingConfigurationMismatch);
        }

        let expected_subject = connection
            .configuration
            .as_option()
            .and_then(|configuration| configuration.provider_subject.as_option())
            .map(|subject| subject.value.as_str());
        if evidence.provider_subject.as_ref().map(ProviderSubject::as_str) != expected_subject {
            return Err(ActivateProviderConnectionError::ProviderSubjectMismatch);
        }

        let activated = v1alpha1::ProviderConnectionActivated {
            connection_id: MessageField::some(v1alpha1::ProviderConnectionId {
                value: state_id.to_string(),
            }),
            binding_id: MessageField::some(v1alpha1::CredentialBindingId {
                value: pending.id.to_string(),
            }),
            validation: MessageField::some(command.validation.to_validation_ref()),
        };
        Ok(Decision::event(v1alpha1::ProviderConnectionEvent {
            event: Some(v1alpha1::provider_connection_event::Event::Activated(Box::new(
                activated,
            ))),
        }))
    }
}
