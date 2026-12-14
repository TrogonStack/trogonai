use buffa::MessageField;
use trogon_decider::{Decider, Decision, WritePrecondition};
use trogonai_proto::model_access::provider_connections::{state::v1alpha1 as state_v1, v1alpha1};

use super::domain::ProviderConnectionId;
use super::validation::{ProviderConnectionValidationError, validate_state};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokeProviderConnection {
    connection_id: ProviderConnectionId,
}

impl RevokeProviderConnection {
    pub fn new(connection_id: ProviderConnectionId) -> Self {
        Self { connection_id }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RevokeProviderConnectionError {
    #[error("provider connection has not been registered")]
    NotFound,
    #[error("provider connection has been permanently revoked")]
    Revoked,
    #[error("provider connection state is invalid: {0}")]
    InvalidState(#[source] ProviderConnectionValidationError),
    #[error("command connection id does not match the stream state")]
    ConnectionIdMismatch,
}

impl TryFrom<v1alpha1::RevokeProviderConnection> for RevokeProviderConnection {
    type Error = super::domain::ProviderConnectionIdError;

    fn try_from(value: v1alpha1::RevokeProviderConnection) -> Result<Self, Self::Error> {
        let id = value
            .connection_id
            .as_option()
            .ok_or(super::domain::ProviderConnectionIdError::Empty)?;
        Ok(Self {
            connection_id: ProviderConnectionId::try_from(id)?,
        })
    }
}

impl Decider for RevokeProviderConnection {
    type StreamId = ProviderConnectionId;
    type State = super::state::ProviderConnectionState;
    type Event = v1alpha1::ProviderConnectionEvent;
    type DecideError = RevokeProviderConnectionError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.connection_id
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        validate_state(state).map_err(RevokeProviderConnectionError::InvalidState)?;
        let connection = match state.state.as_ref() {
            Some(state_v1::state::State::Present(connection)) => connection,
            Some(state_v1::state::State::Missing(_)) | None => {
                return Err(RevokeProviderConnectionError::NotFound);
            }
        };

        let state_id = connection
            .id
            .as_option()
            .ok_or(RevokeProviderConnectionError::NotFound)?;
        let state_id = ProviderConnectionId::try_from(state_id).map_err(|_| RevokeProviderConnectionError::NotFound)?;
        if state_id != command.connection_id {
            return Err(RevokeProviderConnectionError::ConnectionIdMismatch);
        }

        match connection.lifecycle.as_known() {
            Some(v1alpha1::ProviderConnectionLifecycle::Pending)
            | Some(v1alpha1::ProviderConnectionLifecycle::Active) => {}
            Some(v1alpha1::ProviderConnectionLifecycle::Revoked) => {
                return Err(RevokeProviderConnectionError::Revoked);
            }
            Some(v1alpha1::ProviderConnectionLifecycle::Unspecified) | None => {
                return Err(RevokeProviderConnectionError::InvalidState(
                    ProviderConnectionValidationError::InvalidConnectionLifecycle {
                        value: connection.lifecycle.to_i32(),
                    },
                ));
            }
        }

        Ok(Decision::event(v1alpha1::ProviderConnectionEvent {
            event: Some(
                v1alpha1::ProviderConnectionRevoked {
                    connection_id: MessageField::some(v1alpha1::ProviderConnectionId {
                        value: state_id.to_string(),
                    }),
                }
                .into(),
            ),
        }))
    }
}
