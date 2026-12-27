use buffa::MessageField;
use trogon_decider::{Decider, Decision, WritePrecondition};
use trogonai_proto::model_access::provider_connections::{state::v1alpha1 as state_v1, v1alpha1};

use super::domain::{
    CredentialBindingId, ProviderConnectionId, ProviderSubject, ProviderValidationEvidenceError, Sha256Digest,
    Sha256DigestError, TrustedProviderValidationReceipt, VerifiedProviderValidation,
};
use super::validation::{ProviderConnectionValidationError, validate_state};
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
    #[error("provider connection has been permanently revoked")]
    Revoked,
    #[error("provider connection state is invalid: {0}")]
    InvalidState(#[source] ProviderConnectionValidationError),
    #[error("command connection id does not match the stream state")]
    ConnectionIdMismatch,
    #[error("pending connection has no pending binding")]
    PendingBindingMissing,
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
    #[error("registered configuration digest is invalid: {0}")]
    InvalidConfigurationDigest(#[source] Sha256DigestError),
    #[error("registered binding configuration digest is invalid: {0}")]
    InvalidBindingConfigurationDigest(#[source] Sha256DigestError),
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

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        validate_state(state).map_err(ActivateProviderConnectionError::InvalidState)?;
        let connection = match state.state.as_ref() {
            Some(state_v1::state::State::Present(connection)) => connection,
            Some(state_v1::state::State::Missing(_)) | None => {
                return Err(ActivateProviderConnectionError::NotFound);
            }
        };

        let state_id = connection
            .id
            .as_option()
            .ok_or(ActivateProviderConnectionError::NotFound)?;
        let state_id =
            ProviderConnectionId::try_from(state_id).map_err(|_| ActivateProviderConnectionError::NotFound)?;
        if state_id != command.connection_id {
            return Err(ActivateProviderConnectionError::ConnectionIdMismatch);
        }

        match connection.lifecycle.as_known() {
            Some(v1alpha1::ProviderConnectionLifecycle::Pending) => {}
            Some(v1alpha1::ProviderConnectionLifecycle::Active) => {
                return Err(ActivateProviderConnectionError::NotPending);
            }
            Some(v1alpha1::ProviderConnectionLifecycle::Revoked) => {
                return Err(ActivateProviderConnectionError::Revoked);
            }
            Some(v1alpha1::ProviderConnectionLifecycle::Unspecified) | None => {
                return Err(ActivateProviderConnectionError::InvalidState(
                    ProviderConnectionValidationError::InvalidConnectionLifecycle {
                        value: connection.lifecycle.to_i32(),
                    },
                ));
            }
        }

        let pending_binding = connection
            .bindings
            .iter()
            .find(|binding| binding.lifecycle.as_known() == Some(v1alpha1::CredentialBindingLifecycle::Pending))
            .ok_or(ActivateProviderConnectionError::PendingBindingMissing)?;
        let pending_binding_id = pending_binding
            .binding
            .as_option()
            .and_then(|binding| binding.id.as_option())
            .ok_or(ActivateProviderConnectionError::PendingBindingMissing)?;
        let pending_binding_id = CredentialBindingId::try_from(pending_binding_id)
            .map_err(|_| ActivateProviderConnectionError::PendingBindingMissing)?;
        // No evidence can activate a binding that no driver executes.
        executable_authentication(
            pending_binding
                .binding
                .as_option()
                .and_then(|binding| binding.configuration.as_option()),
        )?;

        let evidence = command.validation.evidence();
        if evidence.connection_id != command.connection_id {
            return Err(ActivateProviderConnectionError::ValidationConnectionMismatch);
        }
        if evidence.binding_id != pending_binding_id {
            return Err(ActivateProviderConnectionError::ValidationBindingMismatch);
        }

        let configuration_digest = connection
            .configuration_digest
            .as_option()
            .ok_or(ActivateProviderConnectionError::ValidationConfigurationMismatch)?;
        let configuration_digest = Sha256Digest::from_digest(configuration_digest)
            .map_err(ActivateProviderConnectionError::InvalidConfigurationDigest)?;
        if evidence.configuration_digest != configuration_digest {
            return Err(ActivateProviderConnectionError::ValidationConfigurationMismatch);
        }

        let binding_digest = pending_binding
            .binding
            .as_option()
            .and_then(|binding| binding.configuration_digest.as_option())
            .ok_or(ActivateProviderConnectionError::ValidationBindingConfigurationMismatch)?;
        let binding_digest = Sha256Digest::from_digest(binding_digest)
            .map_err(ActivateProviderConnectionError::InvalidBindingConfigurationDigest)?;
        if evidence.binding_configuration_digest != binding_digest {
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
                value: pending_binding_id.to_string(),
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
