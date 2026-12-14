use async_nats::jetstream::stream::{Config, InfoError, Stream};
use async_nats::subject::SubjectError;
use buffa::{Message, MessageName};
use trogon_decider::Evolve;
use trogon_decider_nats::{
    ProtectedHistoryError, StreamStoreError, StreamSubject, SubjectScope, SubjectScopeError,
    read_subject_stream_bounded, require_protected_history, subject_current_position,
};
use trogon_decider_runtime::{StreamEvent, StreamPosition};
use trogon_secrets_client::TenantAccount;
use trogonai_proto::model_access::provider_connections::{state::v1alpha1 as state_v1, v1alpha1};
use v1alpha1::provider_connection_event::Event;

use super::commands::domain::{ProviderConnectionId, ProviderValidationId};
use super::commands::{EvolveError, ProviderConnectionState};

use super::constants::SUPPORTED_HISTORY_LENGTH;

/// Folds the protected, tenant-scoped event history of a Provider Connection.
#[derive(Clone, Debug)]
pub struct ProviderConnectionHistory {
    events: Stream,
    scope: SubjectScope,
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderConnectionHistoryError {
    #[error("invalid provider connection history subject prefix")]
    Scope(#[from] SubjectScopeError),
    #[error("invalid provider connection history subject")]
    Subject(#[from] SubjectError),
    #[error("provider connection id must be a single concrete subject token")]
    InvalidConnectionToken,
    #[error("provider connection history does not meet the event retention requirements")]
    Protection(#[from] ProtectedHistoryError),
    #[error("provider connection history must be written directly under the configured subject prefix")]
    Topology,
    #[error("could not inspect provider connection history")]
    Info(#[from] InfoError),
    #[error("could not read provider connection history")]
    Read(#[from] StreamStoreError),
    #[error("provider connection replay did not reach the observed history position")]
    Incomplete,
    #[error("provider connection history changed during replay")]
    Changed,
    #[error("unsupported provider connection event type at {position}")]
    EventType { position: StreamPosition },
    #[error("invalid provider connection event payload at {position}")]
    Decode {
        position: StreamPosition,
        #[source]
        source: buffa::DecodeError,
    },
    #[error("provider connection event at {position} failed to evolve state")]
    Evolve {
        position: StreamPosition,
        #[source]
        source: EvolveError,
    },
    #[error("provider connection identity does not match its history subject")]
    ConnectionMismatch,
}

pub(super) struct LoadedHistory {
    pub state: ProviderConnectionState,
    pub events: Vec<StreamEvent>,
}

impl LoadedHistory {
    pub fn position(&self) -> Option<StreamPosition> {
        self.events.last().map(|event| event.stream_position)
    }
}

impl ProviderConnectionHistory {
    /// Opens an existing protected stream with subjects `{prefix}.*.*`.
    pub fn new(events: Stream, subject_prefix: &str) -> Result<Self, ProviderConnectionHistoryError> {
        let scope = SubjectScope::new(subject_prefix)?;
        StreamSubject::new(scope.as_prefix().trim_end_matches('.'))?;
        verify_stream_config(&events.cached_info().config, &scope)?;
        Ok(Self { events, scope })
    }

    /// Returns the exact history subject for a trusted tenant and connection.
    pub fn subject(
        &self,
        tenant: &TenantAccount,
        connection_id: &ProviderConnectionId,
    ) -> Result<StreamSubject, ProviderConnectionHistoryError> {
        let token = connection_id.as_str();
        if token.contains(['.', '*', '>']) || token.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
            return Err(ProviderConnectionHistoryError::InvalidConnectionToken);
        }
        Ok(StreamSubject::new(format!(
            "{}{tenant}.{token}",
            self.scope.as_prefix()
        ))?)
    }

    /// Reads from JetStream on each call. The caller supplies the tenant from
    /// trusted authorization context and fences the subsequent dispatch.
    pub async fn load(
        &self,
        tenant: &TenantAccount,
        connection_id: &ProviderConnectionId,
    ) -> Result<ProviderConnectionState, ProviderConnectionHistoryError> {
        let subject = self.subject(tenant, connection_id)?;
        Ok(self.read_history(&subject, connection_id).await?.state)
    }

    /// Reads the connection and activation receipt reference from the same
    /// protected history snapshot. The receipt applies only while active.
    pub async fn load_active(
        &self,
        tenant: &TenantAccount,
        connection_id: &ProviderConnectionId,
    ) -> Result<Option<(ProviderConnectionState, ProviderValidationId)>, ProviderConnectionHistoryError> {
        let subject = self.subject(tenant, connection_id)?;
        let loaded = self.read_history(&subject, connection_id).await?;
        let Some(state_v1::state::State::Present(connection)) = loaded.state.state.as_ref() else {
            return Ok(None);
        };
        if connection.lifecycle.as_known() != Some(v1alpha1::ProviderConnectionLifecycle::Active) {
            return Ok(None);
        }
        let receipt = loaded
            .events
            .iter()
            .find_map(|event| match decode_event(event).ok()?.event {
                Some(Event::Activated(activated)) => {
                    ProviderValidationId::try_from(activated.validation.as_option()?).ok()
                }
                _ => None,
            });
        Ok(receipt.map(|id| (loaded.state, id)))
    }

    pub(super) async fn read_history(
        &self,
        subject: &StreamSubject,
        connection_id: &ProviderConnectionId,
    ) -> Result<LoadedHistory, ProviderConnectionHistoryError> {
        verify_stream_config(&self.events.get_info().await?.config, &self.scope)?;
        let Some(position) = subject_current_position(&self.events, subject).await? else {
            return Ok(LoadedHistory {
                state: ProviderConnectionState::default(),
                events: Vec::new(),
            });
        };
        let events = read_subject_stream_bounded(
            &self.events,
            connection_id.as_str(),
            subject.as_str(),
            1,
            position.as_u64(),
            SUPPORTED_HISTORY_LENGTH,
        )
        .await?;

        if events.last().map(|stored| stored.stream_position) != Some(position) {
            return Err(ProviderConnectionHistoryError::Incomplete);
        }
        let state = fold_events(connection_id, &events)?;
        if subject_current_position(&self.events, subject).await? != Some(position) {
            return Err(ProviderConnectionHistoryError::Changed);
        }
        Ok(LoadedHistory { state, events })
    }
}

fn verify_stream_config(config: &Config, scope: &SubjectScope) -> Result<(), ProviderConnectionHistoryError> {
    require_protected_history(config)?;
    if config.subjects != [format!("{}*.*", scope.as_prefix())]
        || config.mirror.is_some()
        || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
        || config.republish.is_some()
    {
        return Err(ProviderConnectionHistoryError::Topology);
    }
    Ok(())
}

pub(super) fn fold_events(
    connection_id: &ProviderConnectionId,
    events: &[StreamEvent],
) -> Result<ProviderConnectionState, ProviderConnectionHistoryError> {
    let mut state = ProviderConnectionState::default();
    if events.is_empty() {
        return Ok(state);
    }
    for stored in events {
        let event = decode_event(stored)?;
        state = state
            .evolve(&event)
            .map_err(|source| ProviderConnectionHistoryError::Evolve {
                position: stored.stream_position,
                source,
            })?;
    }

    match state.state.as_ref() {
        Some(state_v1::state::State::Present(connection))
            if connection
                .id
                .as_option()
                .is_some_and(|id| id.value == connection_id.as_str()) =>
        {
            Ok(state)
        }
        _ => Err(ProviderConnectionHistoryError::ConnectionMismatch),
    }
}

fn decode_event(stored: &StreamEvent) -> Result<v1alpha1::ProviderConnectionEvent, ProviderConnectionHistoryError> {
    let position = stored.stream_position;
    let payload = &stored.event.content;
    let case = match stored.event.r#type.as_str() {
        v1alpha1::ProviderConnectionRegistered::FULL_NAME => {
            v1alpha1::ProviderConnectionRegistered::decode_from_slice(payload).map(Event::from)
        }
        v1alpha1::ProviderConnectionActivated::FULL_NAME => {
            v1alpha1::ProviderConnectionActivated::decode_from_slice(payload).map(Event::from)
        }
        v1alpha1::ProviderConnectionRevoked::FULL_NAME => {
            v1alpha1::ProviderConnectionRevoked::decode_from_slice(payload).map(Event::from)
        }
        _ => return Err(ProviderConnectionHistoryError::EventType { position }),
    }
    .map_err(|source| ProviderConnectionHistoryError::Decode { position, source })?;
    Ok(v1alpha1::ProviderConnectionEvent { event: Some(case) })
}

#[cfg(test)]
mod tests;
