use buffa::MessageField;
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_proto::model_access::provider_connections::{state::v1alpha1 as state_v1, v1alpha1};

use super::domain::ProviderConnectionId;
use super::validation::{ProviderConnectionValidationError, validate_registration};

#[derive(Debug, Clone, PartialEq)]
pub struct RegisterProviderConnection {
    id: ProviderConnectionId,
    registration: v1alpha1::ProviderConnectionRegistration,
}

impl RegisterProviderConnection {
    pub fn registration(&self) -> &v1alpha1::ProviderConnectionRegistration {
        &self.registration
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegisterProviderConnectionError {
    #[error("provider connection state is missing")]
    MissingState,
    #[error("provider connection is already registered")]
    AlreadyRegistered,
}

impl TryFrom<v1alpha1::RegisterProviderConnection> for RegisterProviderConnection {
    type Error = ProviderConnectionValidationError;

    fn try_from(value: v1alpha1::RegisterProviderConnection) -> Result<Self, Self::Error> {
        let registration = value
            .registration
            .into_option()
            .ok_or(ProviderConnectionValidationError::MissingRegistration)?;
        validate_registration(&registration)?;
        let id = registration
            .id
            .as_option()
            .ok_or(ProviderConnectionValidationError::MissingConnectionId)?;
        let id =
            ProviderConnectionId::try_from(id).map_err(|_| ProviderConnectionValidationError::MissingConnectionId)?;
        Ok(Self { id, registration })
    }
}

impl Decider for RegisterProviderConnection {
    type StreamId = ProviderConnectionId;
    type State = super::state::ProviderConnectionState;
    type Event = v1alpha1::ProviderConnectionEvent;
    type DecideError = RegisterProviderConnectionError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.id
    }

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        match state.state.as_ref() {
            Some(state_v1::state::State::Missing(_)) => Ok(Decision::event(v1alpha1::ProviderConnectionEvent {
                event: Some(v1alpha1::provider_connection_event::Event::Registered(Box::new(
                    v1alpha1::ProviderConnectionRegistered {
                        registration: MessageField::some(command.registration.clone()),
                    },
                ))),
            })),
            Some(state_v1::state::State::Present(_)) => Err(RegisterProviderConnectionError::AlreadyRegistered),
            None => Err(RegisterProviderConnectionError::MissingState),
        }
    }
}
