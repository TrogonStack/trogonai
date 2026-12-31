use buffa::MessageField;
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
use trogonai_proto::model_access::provider_connections::v1alpha1;

use super::domain::ProviderConnectionId;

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

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let (registered, _) = state.registered().ok_or(RevokeProviderConnectionError::NotFound)?;
        let state_id = &registered.id;
        if state_id != &command.connection_id {
            return Err(RevokeProviderConnectionError::ConnectionIdMismatch);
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
