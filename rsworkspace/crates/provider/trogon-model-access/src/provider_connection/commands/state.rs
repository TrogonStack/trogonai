use std::ops::Deref;

use buffa::EnumValue;
use trogon_decider::{Evolve, StateSnapshot, Terminal};
use trogonai_proto::model_access::provider_connections::{state::v1alpha1 as state_v1, v1alpha1};

use super::domain::{CredentialBindingId, ProviderConnectionId, ProviderValidationId};
use super::validation::{
    ProviderConnectionValidationError, RegisteredConnection, restore_connection, validate_registration,
};

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderConnectionState(state_v1::State, Option<RegisteredConnection>);

impl ProviderConnectionState {
    pub(super) fn registered(&self) -> Option<(&RegisteredConnection, &state_v1::ProviderConnection)> {
        match (&self.1, &self.0.state) {
            (Some(registered), Some(state_v1::state::State::Present(connection))) => Some((registered, connection)),
            _ => None,
        }
    }
}

impl Default for ProviderConnectionState {
    fn default() -> Self {
        Self(
            state_v1::State {
                state: Some(state_v1::state::State::Missing(Box::default())),
            },
            None,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderConnectionOutcome {
    Revoked,
}

impl Terminal for ProviderConnectionState {
    type Outcome = ProviderConnectionOutcome;

    fn terminal_outcome(&self) -> Option<&Self::Outcome> {
        self.registered()
            .is_some_and(|(_, connection)| {
                connection.lifecycle.as_known() == Some(v1alpha1::ProviderConnectionLifecycle::Revoked)
            })
            .then_some(&ProviderConnectionOutcome::Revoked)
    }
}

impl Evolve<v1alpha1::ProviderConnectionEvent> for ProviderConnectionState {
    type Error = EvolveError;

    fn evolve(self, event: &v1alpha1::ProviderConnectionEvent) -> Result<Self, Self::Error> {
        transition(self.0, event)
    }
}

impl Deref for ProviderConnectionState {
    type Target = state_v1::State;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl TryFrom<state_v1::State> for ProviderConnectionState {
    type Error = ProviderConnectionValidationError;

    fn try_from(value: state_v1::State) -> Result<Self, Self::Error> {
        let registered = restore_connection(&value)?;
        Ok(Self(value, registered))
    }
}

impl From<ProviderConnectionState> for state_v1::State {
    fn from(value: ProviderConnectionState) -> Self {
        value.0
    }
}

impl AsRef<state_v1::State> for ProviderConnectionState {
    fn as_ref(&self) -> &state_v1::State {
        &self.0
    }
}

impl StateSnapshot for ProviderConnectionState {
    type Payload = state_v1::State;
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EvolveError {
    #[error("provider connection event is missing")]
    MissingEvent,
    #[error("provider connection event precedes registration")]
    EventBeforeRegistration,
    #[error("provider connection is already registered")]
    AlreadyRegistered,
    #[error("provider connection activation requires a pending connection")]
    NotPending,
    #[error("provider connection is already revoked")]
    AlreadyRevoked,
    #[error("provider connection event is missing its connection id")]
    MissingConnectionId,
    #[error("provider connection event is missing its binding id")]
    MissingBindingId,
    #[error("provider connection event is missing its validation")]
    MissingValidation,
    #[error("provider connection event names another connection")]
    ConnectionIdMismatch,
    #[error("provider connection activation does not name the pending binding")]
    BindingNotPending,
    #[error("provider connection event is not supported by this decider slice")]
    UnsupportedEvent,
    #[error("provider connection id is invalid: {0}")]
    InvalidConnectionId(#[from] super::domain::ProviderConnectionIdError),
    #[error("credential binding id is invalid: {0}")]
    InvalidBindingId(#[from] super::domain::CredentialBindingIdError),
    #[error("provider validation id is invalid: {0}")]
    InvalidValidationId(#[from] super::domain::ProviderValidationIdError),
    #[error("provider connection contract is invalid: {0}")]
    InvalidContract(#[from] ProviderConnectionValidationError),
}

pub fn evolve(
    state: state_v1::State,
    event: &v1alpha1::ProviderConnectionEvent,
) -> Result<state_v1::State, EvolveError> {
    let state = ProviderConnectionState::try_from(state)?;
    Ok(state.evolve(event)?.into())
}

fn transition(
    state: state_v1::State,
    event: &v1alpha1::ProviderConnectionEvent,
) -> Result<ProviderConnectionState, EvolveError> {
    let event = event.event.as_ref().ok_or(EvolveError::MissingEvent)?;

    match event {
        v1alpha1::provider_connection_event::Event::Registered(registered) => {
            if matches!(state.state, Some(state_v1::state::State::Present(_))) {
                return Err(EvolveError::AlreadyRegistered);
            }
            let registration = registered
                .registration
                .as_option()
                .ok_or(ProviderConnectionValidationError::MissingRegistration)?;
            validate_registration(registration)?;

            let connection = state_v1::ProviderConnection {
                id: registration.id.clone(),
                configuration: registration.configuration.clone(),
                configuration_digest: registration.configuration_digest.clone(),
                profile: registration.profile.clone(),
                routing_policy: registration.routing_policy.clone(),
                lifecycle: EnumValue::from(v1alpha1::ProviderConnectionLifecycle::Pending),
                bindings: vec![state_v1::BindingState {
                    binding: registration.initial_binding.clone(),
                    lifecycle: EnumValue::from(v1alpha1::CredentialBindingLifecycle::Pending),
                }],
                configuration_bytes: registration.configuration_bytes.clone(),
            };
            let next = state_v1::State {
                state: Some(state_v1::state::State::Present(Box::new(connection))),
            };
            ProviderConnectionState::try_from(next).map_err(Into::into)
        }
        v1alpha1::provider_connection_event::Event::Activated(activated) => {
            let connection = present_connection(&state)?;
            let connection_id = event_connection_id(activated.connection_id.as_option())?;
            ensure_connection_id(connection, &connection_id)?;

            match connection.lifecycle.as_known() {
                Some(v1alpha1::ProviderConnectionLifecycle::Pending) => {}
                Some(v1alpha1::ProviderConnectionLifecycle::Active) => return Err(EvolveError::NotPending),
                Some(v1alpha1::ProviderConnectionLifecycle::Revoked) => return Err(EvolveError::AlreadyRevoked),
                Some(v1alpha1::ProviderConnectionLifecycle::Unspecified) | None => {
                    return Err(ProviderConnectionValidationError::InvalidConnectionLifecycle {
                        value: connection.lifecycle.to_i32(),
                    }
                    .into());
                }
            }

            let event_binding_id = event_binding_id(activated.binding_id.as_option())?;
            let pending_binding = connection
                .bindings
                .iter()
                .find(|binding| binding.lifecycle.as_known() == Some(v1alpha1::CredentialBindingLifecycle::Pending))
                .ok_or(EvolveError::BindingNotPending)?;
            let pending_id = pending_binding
                .binding
                .as_option()
                .and_then(|binding| binding.id.as_option())
                .ok_or(EvolveError::BindingNotPending)?;
            if CredentialBindingId::try_from(pending_id)? != event_binding_id {
                return Err(EvolveError::BindingNotPending);
            }

            let validation = activated.validation.as_option().ok_or(EvolveError::MissingValidation)?;
            ProviderValidationId::try_from(validation)?;

            let mut next_connection = connection.clone();
            next_connection.lifecycle = EnumValue::from(v1alpha1::ProviderConnectionLifecycle::Active);
            for binding in &mut next_connection.bindings {
                if binding.lifecycle.as_known() == Some(v1alpha1::CredentialBindingLifecycle::Pending) {
                    binding.lifecycle = EnumValue::from(v1alpha1::CredentialBindingLifecycle::Active);
                }
            }
            let next = state_v1::State {
                state: Some(state_v1::state::State::Present(Box::new(next_connection))),
            };
            ProviderConnectionState::try_from(next).map_err(Into::into)
        }
        v1alpha1::provider_connection_event::Event::Revoked(revoked) => {
            let connection = present_connection(&state)?;
            let connection_id = event_connection_id(revoked.connection_id.as_option())?;
            ensure_connection_id(connection, &connection_id)?;

            match connection.lifecycle.as_known() {
                Some(v1alpha1::ProviderConnectionLifecycle::Pending)
                | Some(v1alpha1::ProviderConnectionLifecycle::Active) => {}
                Some(v1alpha1::ProviderConnectionLifecycle::Revoked) => return Err(EvolveError::AlreadyRevoked),
                Some(v1alpha1::ProviderConnectionLifecycle::Unspecified) | None => {
                    return Err(ProviderConnectionValidationError::InvalidConnectionLifecycle {
                        value: connection.lifecycle.to_i32(),
                    }
                    .into());
                }
            }

            let mut next_connection = connection.clone();
            next_connection.lifecycle = EnumValue::from(v1alpha1::ProviderConnectionLifecycle::Revoked);
            for binding in &mut next_connection.bindings {
                binding.lifecycle = EnumValue::from(v1alpha1::CredentialBindingLifecycle::Revoked);
            }
            let next = state_v1::State {
                state: Some(state_v1::state::State::Present(Box::new(next_connection))),
            };
            ProviderConnectionState::try_from(next).map_err(Into::into)
        }
        v1alpha1::provider_connection_event::Event::BindingReplaced(_)
        | v1alpha1::provider_connection_event::Event::BindingRevoked(_)
        | v1alpha1::provider_connection_event::Event::ProfileSet(_)
        | v1alpha1::provider_connection_event::Event::RoutingPolicySet(_) => Err(EvolveError::UnsupportedEvent),
    }
}

fn present_connection(state: &state_v1::State) -> Result<&state_v1::ProviderConnection, EvolveError> {
    match state.state.as_ref() {
        Some(state_v1::state::State::Present(connection)) => Ok(connection),
        Some(state_v1::state::State::Missing(_)) => Err(EvolveError::EventBeforeRegistration),
        None => Err(ProviderConnectionValidationError::MissingState.into()),
    }
}

fn event_connection_id(id: Option<&v1alpha1::ProviderConnectionId>) -> Result<ProviderConnectionId, EvolveError> {
    let id = id.ok_or(EvolveError::MissingConnectionId)?;
    Ok(ProviderConnectionId::try_from(id)?)
}

fn event_binding_id(id: Option<&v1alpha1::CredentialBindingId>) -> Result<CredentialBindingId, EvolveError> {
    let id = id.ok_or(EvolveError::MissingBindingId)?;
    Ok(CredentialBindingId::try_from(id)?)
}

fn ensure_connection_id(
    connection: &state_v1::ProviderConnection,
    event_id: &ProviderConnectionId,
) -> Result<(), EvolveError> {
    let state_id = connection
        .id
        .as_option()
        .ok_or(ProviderConnectionValidationError::MissingConnectionId)?;
    if &ProviderConnectionId::try_from(state_id)? != event_id {
        return Err(EvolveError::ConnectionIdMismatch);
    }
    Ok(())
}
