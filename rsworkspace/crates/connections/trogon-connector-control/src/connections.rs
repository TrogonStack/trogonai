//! Connection aggregate: one consented provider authority.
//!
//! The stream holds lifecycle, configuration, and authorization facts only.
//! Credential material stays in custody behind opaque references.

use buffa::{Message as _, MessageName as _};
use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, TerminalCheck, WritePrecondition};
use trogon_decider_runtime::{EventData, EventDecode, EventEncode, EventIdentity, EventPayloadError, EventType};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_connections_proto::connections::state::v1alpha1::{self as state_v1, Connection};
use trogonai_connections_proto::connections::v1alpha1 as v1;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectionEvolveError {
    #[error("connection stream already has a genesis event")]
    AlreadyReserved,
    #[error("connection stream has no genesis event")]
    MissingGenesis,
    #[error("connection lifecycle does not allow this event")]
    LifecycleConflict,
    #[error("connection event is missing its payload")]
    MissingEvent,
    #[error("connection event is invalid: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectionDecideError {
    #[error("connection already exists")]
    AlreadyExists,
    #[error("connection does not exist")]
    NotFound,
    #[error("connection lifecycle does not allow this command")]
    LifecycleConflict,
    #[error("connection id is required")]
    MissingConnectionId,
    #[error("owner is required")]
    MissingOwner,
    #[error("connector release is required")]
    MissingRelease,
    #[error("resource parent is required")]
    MissingParent,
    #[error("configuration is required")]
    MissingConfiguration,
    #[error("authorization is required")]
    MissingAuthorization,
    #[error("configuration digest must be sha256 over the exact configuration bytes")]
    DigestMismatch,
    #[error("configuration bytes do not decode to the supplied configuration")]
    ConfigurationMismatch,
    #[error("authorization generation must advance by one")]
    GenerationConflict,
    #[error("credential bindings must be nonempty and use unique roles")]
    InvalidBindings,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConnectionState(state_v1::State);

impl ConnectionState {
    pub fn into_present(self) -> Option<Connection> {
        match self.0.state {
            Some(state_v1::state::State::Present(connection)) => Some(*connection),
            _ => None,
        }
    }

    pub fn present(&self) -> Option<&Connection> {
        match &self.0.state {
            Some(state_v1::state::State::Present(connection)) => Some(connection),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionEvent(pub v1::ConnectionEvent);

impl ConnectionEvent {
    pub fn into_inner(self) -> v1::ConnectionEvent {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReserveConnection(pub v1::ReserveConnection);

#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum UpdateConnection {
    Activate(v1::ActivateConnection),
    CompleteReconnect(v1::CompleteReconnect),
    ReplaceBindings(v1::ReplaceCredentialBindings),
    Revoke(v1::RevokeConnection),
    Abort(v1::AbortConnection),
}

fn connection_id(value: &types::ConnectionId) -> Result<&str, ConnectionDecideError> {
    let value = value.value.as_str();
    if value.is_empty() {
        return Err(ConnectionDecideError::MissingConnectionId);
    }
    Ok(value)
}

pub(crate) fn verify_configuration(configuration: &v1::CommittedConfiguration) -> Result<(), ConnectionDecideError> {
    if configuration.configuration_bytes.is_empty() {
        return Err(ConnectionDecideError::MissingConfiguration);
    }
    let digest = configuration
        .configuration_digest
        .as_option()
        .ok_or(ConnectionDecideError::DigestMismatch)?;
    if digest.algorithm != "sha256" || digest.value.len() != 32 {
        return Err(ConnectionDecideError::DigestMismatch);
    }
    let actual = <sha2::Sha256 as sha2::Digest>::digest(&configuration.configuration_bytes);
    if actual.as_slice() != digest.value.as_slice() {
        return Err(ConnectionDecideError::DigestMismatch);
    }
    let decoded = v1::ConnectionConfiguration::decode_from_slice(&configuration.configuration_bytes)
        .map_err(|_| ConnectionDecideError::ConfigurationMismatch)?;
    if configuration.configuration.as_option() != Some(&decoded) {
        return Err(ConnectionDecideError::ConfigurationMismatch);
    }
    Ok(())
}

/// The final disposition of a connection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConnectionOutcome {
    Revoked,
}

impl Terminal for ConnectionState {
    type Outcome = ConnectionOutcome;

    fn terminal_outcome(state: TerminalCheck<Self>) -> Option<Self::Outcome> {
        (state.present()?.lifecycle.as_known()? == v1::ConnectionLifecycle::Revoked)
            .then_some(ConnectionOutcome::Revoked)
    }
}

impl Evolve<ConnectionEvent> for ConnectionState {
    type Error = ConnectionEvolveError;

    fn evolve(self, event: &ConnectionEvent) -> Result<Self, Self::Error> {
        let event = event.0.event.as_ref().ok_or(ConnectionEvolveError::MissingEvent)?;
        match event {
            v1::connection_event::Event::Reserved(reserved) => {
                if self.present().is_some() {
                    return Err(ConnectionEvolveError::AlreadyReserved);
                }
                let connection = Connection {
                    id: reserved.connection_id.clone(),
                    owner: reserved.owner.clone(),
                    lifecycle: v1::ConnectionLifecycle::Pending.into(),
                    connector_release_ref: reserved.connector_release_ref.clone(),
                    provider_app_ref: reserved.provider_app_ref.clone(),
                    resource_parent: reserved.resource_parent.clone(),
                    ..Default::default()
                };
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(connection))),
                }))
            }
            v1::connection_event::Event::Activated(activated) => {
                let mut connection = self.into_present().ok_or(ConnectionEvolveError::MissingGenesis)?;
                if connection.lifecycle.to_i32() != v1::ConnectionLifecycle::Pending as i32 {
                    return Err(ConnectionEvolveError::LifecycleConflict);
                }
                let configuration = activated
                    .configuration
                    .as_option()
                    .ok_or_else(|| ConnectionEvolveError::Invalid("missing configuration".into()))?;
                verify_configuration(configuration)
                    .map_err(|error| ConnectionEvolveError::Invalid(error.to_string()))?;
                if activated
                    .authorization
                    .as_option()
                    .is_none_or(|authorization| authorization.authorization_generation != 1)
                {
                    return Err(ConnectionEvolveError::Invalid(
                        "activation requires authorization generation one".into(),
                    ));
                }
                connection.lifecycle = v1::ConnectionLifecycle::Active.into();
                connection.configuration = activated.configuration.clone();
                connection.authorization = activated.authorization.clone();
                connection.mcp_protected_resource = activated.mcp_protected_resource.clone();
                connection.acknowledged_egress_hosts = activated.egress_acknowledgement.clone();
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(connection))),
                }))
            }
            v1::connection_event::Event::Reconnected(reconnected) => {
                let mut connection = self.into_present().ok_or(ConnectionEvolveError::MissingGenesis)?;
                if matches!(
                    connection.lifecycle.to_i32(),
                    x if x == v1::ConnectionLifecycle::Pending as i32
                        || x == v1::ConnectionLifecycle::Revoked as i32
                        || x == v1::ConnectionLifecycle::Aborted as i32
                ) {
                    return Err(ConnectionEvolveError::LifecycleConflict);
                }
                if reconnected.authorization.as_option().is_none_or(|next| {
                    connection.authorization.authorization_generation.checked_add(1)
                        != Some(next.authorization_generation)
                }) {
                    return Err(ConnectionEvolveError::Invalid(
                        "reconnection must advance authorization by one generation".into(),
                    ));
                }
                connection.lifecycle = v1::ConnectionLifecycle::Active.into();
                connection.authorization = reconnected.authorization.clone();
                connection.mcp_protected_resource = reconnected.mcp_protected_resource.clone();
                connection.health.clear();
                connection.suspension_reasons.clear();
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(connection))),
                }))
            }
            v1::connection_event::Event::CredentialBindingsReplaced(replaced) => {
                let mut connection = self.into_present().ok_or(ConnectionEvolveError::MissingGenesis)?;
                if matches!(
                    connection.lifecycle.to_i32(),
                    x if x == v1::ConnectionLifecycle::Pending as i32
                        || x == v1::ConnectionLifecycle::Revoked as i32
                        || x == v1::ConnectionLifecycle::Aborted as i32
                ) {
                    return Err(ConnectionEvolveError::LifecycleConflict);
                }
                let authorization = connection
                    .authorization
                    .as_option_mut()
                    .ok_or_else(|| ConnectionEvolveError::Invalid("missing authorization".to_owned()))?;
                authorization.bindings = replaced.bindings.clone();
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(connection))),
                }))
            }
            v1::connection_event::Event::Revoked(revoked) => {
                let mut connection = self.into_present().ok_or(ConnectionEvolveError::MissingGenesis)?;
                if connection.lifecycle.to_i32() == v1::ConnectionLifecycle::Revoked as i32 {
                    return Err(ConnectionEvolveError::LifecycleConflict);
                }
                connection.lifecycle = v1::ConnectionLifecycle::Revoked.into();
                connection.revocation = state_v1::Revocation {
                    trigger: revoked.trigger,
                    provider_revoke_outcomes: Vec::new(),
                }
                .into();
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(connection))),
                }))
            }
            v1::connection_event::Event::Aborted(aborted) => {
                let mut connection = self.into_present().ok_or(ConnectionEvolveError::MissingGenesis)?;
                if connection.lifecycle.to_i32() != v1::ConnectionLifecycle::Pending as i32 {
                    return Err(ConnectionEvolveError::LifecycleConflict);
                }
                connection.lifecycle = v1::ConnectionLifecycle::Aborted.into();
                connection.abort_reason = Some(aborted.reason);
                Ok(Self(state_v1::State {
                    state: Some(state_v1::state::State::Present(Box::new(connection))),
                }))
            }
            _ => Err(ConnectionEvolveError::Invalid(
                "event is outside the onboarding fold".to_owned(),
            )),
        }
    }
}

impl Decider for ReserveConnection {
    type StreamId = str;
    type State = ConnectionState;
    type Event = ConnectionEvent;
    type DecideError = ConnectionDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        self.0
            .connection_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default()
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.present().is_some() {
            return Err(ConnectionDecideError::AlreadyExists);
        }
        connection_id(
            command
                .0
                .connection_id
                .as_option()
                .ok_or(ConnectionDecideError::MissingConnectionId)?,
        )?;
        if command.0.owner.is_unset() {
            return Err(ConnectionDecideError::MissingOwner);
        }
        if command.0.connector_release_ref.is_unset() {
            return Err(ConnectionDecideError::MissingRelease);
        }
        if command.0.resource_parent.is_unset() {
            return Err(ConnectionDecideError::MissingParent);
        }
        Ok(Decision::event(ConnectionEvent(v1::ConnectionEvent {
            event: Some(v1::connection_event::Event::Reserved(Box::new(
                v1::ConnectionReserved {
                    connection_id: command.0.connection_id.clone(),
                    owner: command.0.owner.clone(),
                    connector_release_ref: command.0.connector_release_ref.clone(),
                    provider_app_ref: command.0.provider_app_ref.clone(),
                    resource_parent: command.0.resource_parent.clone(),
                },
            ))),
        })))
    }
}

impl Decider for UpdateConnection {
    type StreamId = str;
    type State = ConnectionState;
    type Event = ConnectionEvent;
    type DecideError = ConnectionDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        let id = match self {
            UpdateConnection::Activate(command) => &command.connection_id,
            UpdateConnection::CompleteReconnect(command) => &command.connection_id,
            UpdateConnection::ReplaceBindings(command) => &command.connection_id,
            UpdateConnection::Revoke(command) => &command.connection_id,
            UpdateConnection::Abort(command) => &command.connection_id,
        };
        id.as_option().map(|id| id.value.as_str()).unwrap_or_default()
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let connection = state.present().ok_or(ConnectionDecideError::NotFound)?;
        let lifecycle = connection.lifecycle.to_i32();
        let pending = v1::ConnectionLifecycle::Pending as i32;
        let aborted = v1::ConnectionLifecycle::Aborted as i32;
        let event = match command {
            UpdateConnection::Activate(command) => {
                if lifecycle != pending {
                    return Err(ConnectionDecideError::LifecycleConflict);
                }
                let configuration = command
                    .configuration
                    .as_option()
                    .ok_or(ConnectionDecideError::MissingConfiguration)?;
                verify_configuration(configuration)?;
                let authorization = command
                    .authorization
                    .as_option()
                    .ok_or(ConnectionDecideError::MissingAuthorization)?;
                if authorization.authorization_generation != 1 {
                    return Err(ConnectionDecideError::GenerationConflict);
                }
                v1::connection_event::Event::Activated(Box::new(v1::ConnectionActivated {
                    connection_id: command.connection_id.clone(),
                    configuration: command.configuration.clone(),
                    authorization: command.authorization.clone(),
                    mcp_protected_resource: command.mcp_protected_resource.clone(),
                    egress_acknowledgement: command.egress_acknowledgement.clone(),
                    resource_parent: command.resource_parent.clone(),
                }))
            }
            UpdateConnection::CompleteReconnect(command) => {
                if lifecycle == pending || lifecycle == aborted {
                    return Err(ConnectionDecideError::LifecycleConflict);
                }
                let authorization = command
                    .authorization
                    .as_option()
                    .ok_or(ConnectionDecideError::MissingAuthorization)?;
                if connection.authorization.authorization_generation.checked_add(1)
                    != Some(authorization.authorization_generation)
                {
                    return Err(ConnectionDecideError::GenerationConflict);
                }
                v1::connection_event::Event::Reconnected(Box::new(v1::ConnectionReconnected {
                    connection_id: command.connection_id.clone(),
                    authorization: command.authorization.clone(),
                    mcp_protected_resource: command.mcp_protected_resource.clone(),
                    resource_parent: command.resource_parent.clone(),
                }))
            }
            UpdateConnection::ReplaceBindings(command) => {
                if lifecycle == pending || lifecycle == aborted {
                    return Err(ConnectionDecideError::LifecycleConflict);
                }
                if command.bindings.is_empty() {
                    return Err(ConnectionDecideError::InvalidBindings);
                }
                let mut roles = std::collections::BTreeSet::new();
                for binding in &command.bindings {
                    let role = binding
                        .role
                        .as_option()
                        .map(|role| role.value.as_str())
                        .unwrap_or_default();
                    if role.is_empty() || !roles.insert(role.to_owned()) {
                        return Err(ConnectionDecideError::InvalidBindings);
                    }
                }
                v1::connection_event::Event::CredentialBindingsReplaced(Box::new(v1::CredentialBindingsReplaced {
                    connection_id: command.connection_id.clone(),
                    bindings: command.bindings.clone(),
                    resource_parent: command.resource_parent.clone(),
                }))
            }
            UpdateConnection::Revoke(command) => {
                v1::connection_event::Event::Revoked(Box::new(v1::ConnectionRevoked {
                    connection_id: command.connection_id.clone(),
                    trigger: command.trigger,
                    resource_parent: command.resource_parent.clone(),
                }))
            }
            UpdateConnection::Abort(command) => {
                if lifecycle != pending {
                    return Err(ConnectionDecideError::LifecycleConflict);
                }
                v1::connection_event::Event::Aborted(Box::new(v1::ConnectionAborted {
                    connection_id: command.connection_id.clone(),
                    reason: command.reason,
                    resource_parent: command.resource_parent.clone(),
                }))
            }
        };
        Ok(Decision::event(ConnectionEvent(v1::ConnectionEvent {
            event: Some(event),
        })))
    }
}

impl EventType for ConnectionEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        match self.0.event.as_ref() {
            Some(v1::connection_event::Event::Reserved(_)) => Ok(v1::ConnectionReserved::FULL_NAME),
            Some(v1::connection_event::Event::Activated(_)) => Ok(v1::ConnectionActivated::FULL_NAME),
            Some(v1::connection_event::Event::Reconnected(_)) => Ok(v1::ConnectionReconnected::FULL_NAME),
            Some(v1::connection_event::Event::CredentialBindingsReplaced(_)) => {
                Ok(v1::CredentialBindingsReplaced::FULL_NAME)
            }
            Some(v1::connection_event::Event::Revoked(_)) => Ok(v1::ConnectionRevoked::FULL_NAME),
            Some(v1::connection_event::Event::Aborted(_)) => Ok(v1::ConnectionAborted::FULL_NAME),
            Some(_) => Err(EventPayloadError::MissingEvent),
            None => Err(EventPayloadError::MissingEvent),
        }
    }
}

impl EventEncode for ConnectionEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        match self.0.event.as_ref() {
            Some(v1::connection_event::Event::Reserved(event)) => Ok(event.encode_to_vec()),
            Some(v1::connection_event::Event::Activated(event)) => Ok(event.encode_to_vec()),
            Some(v1::connection_event::Event::Reconnected(event)) => Ok(event.encode_to_vec()),
            Some(v1::connection_event::Event::CredentialBindingsReplaced(event)) => Ok(event.encode_to_vec()),
            Some(v1::connection_event::Event::Revoked(event)) => Ok(event.encode_to_vec()),
            Some(v1::connection_event::Event::Aborted(event)) => Ok(event.encode_to_vec()),
            Some(_) => Err(EventPayloadError::MissingEvent),
            None => Err(EventPayloadError::MissingEvent),
        }
    }
}

impl EventDecode for ConnectionEvent {
    type Error = EventPayloadError<buffa::DecodeError>;

    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        let decoded = if event.event_type == v1::ConnectionReserved::FULL_NAME {
            v1::ConnectionReserved::decode_from_slice(event.payload)
                .map(|event| v1::connection_event::Event::Reserved(Box::new(event)))
        } else if event.event_type == v1::ConnectionActivated::FULL_NAME {
            v1::ConnectionActivated::decode_from_slice(event.payload)
                .map(|event| v1::connection_event::Event::Activated(Box::new(event)))
        } else if event.event_type == v1::ConnectionReconnected::FULL_NAME {
            v1::ConnectionReconnected::decode_from_slice(event.payload)
                .map(|event| v1::connection_event::Event::Reconnected(Box::new(event)))
        } else if event.event_type == v1::CredentialBindingsReplaced::FULL_NAME {
            v1::CredentialBindingsReplaced::decode_from_slice(event.payload)
                .map(|event| v1::connection_event::Event::CredentialBindingsReplaced(Box::new(event)))
        } else if event.event_type == v1::ConnectionRevoked::FULL_NAME {
            v1::ConnectionRevoked::decode_from_slice(event.payload)
                .map(|event| v1::connection_event::Event::Revoked(Box::new(event)))
        } else if event.event_type == v1::ConnectionAborted::FULL_NAME {
            v1::ConnectionAborted::decode_from_slice(event.payload)
                .map(|event| v1::connection_event::Event::Aborted(Box::new(event)))
        } else {
            return Ok(None);
        };
        match decoded {
            Ok(event) => Ok(Some(ConnectionEvent(v1::ConnectionEvent { event: Some(event) }))),
            Err(error) => Err(EventPayloadError::Decode(error)),
        }
    }
}

impl EventIdentity for ConnectionEvent {}
