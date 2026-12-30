use std::time::SystemTime;

use async_nats::header::NATS_EXPECTED_STREAM;
use async_nats::jetstream::Context;
use async_nats::jetstream::context::{GetStreamError, PublishAckFuture, PublishError};
use async_nats::jetstream::message::OutboundMessage;
use buffa::{Message, MessageName};
use trogon_decider::{Decider, DecisionError, WritePrecondition, evaluate_decision};
use trogon_decider_nats::{StreamStoreError, StreamSubject, append_stream};
use trogon_decider_runtime::{CommandId, Event, EventId, StreamEvent, StreamPosition};
use trogon_nats::jetstream::JetStreamPublishMessage;
use trogon_secrets_client::TenantAccount;
use trogonai_proto::model_access::provider_connections::v1alpha1;
use trogonai_proto::model_access::provider_connections::v1alpha1::provider_connection_event::Event as Transition;

use super::commands::domain::{ProviderConnectionId, ProviderValidationId};
use super::commands::{
    ActivateProviderConnection, ActivateProviderConnectionError, EvolveError, ProviderConnectionOutcome,
    ProviderConnectionState, RegisterProviderConnection, RegisterProviderConnectionError, RevokeProviderConnection,
    RevokeProviderConnectionError,
};
use super::history::{LoadedHistory, ProviderConnectionHistory, ProviderConnectionHistoryError, fold_events};

/// Operator-side access to the authoritative connection stream. The caller must
/// authenticate the operator and authorize the concrete tenant and connection
/// before calling these methods.
#[derive(Clone)]
pub struct ProviderConnectionManagement {
    history: ProviderConnectionHistory,
    publisher: ProtectedStreamPublisher,
}

/// The folded connection at a position on its history subject.
#[derive(Debug, PartialEq)]
pub struct ProviderConnectionSnapshot {
    pub state: ProviderConnectionState,
    pub revision: Option<StreamPosition>,
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderConnectionManagementError {
    #[error("could not open the provider connection history stream")]
    Open(#[source] GetStreamError),
    #[error("could not read protected provider connection history")]
    History(#[from] ProviderConnectionHistoryError),
    #[error("provider connection operation is no longer authorized")]
    Denied,
    #[error("provider connection is already registered")]
    AlreadyRegistered,
    #[error("provider connection revision changed: expected {expected:?}, observed {actual:?}")]
    RevisionConflict {
        expected: Option<StreamPosition>,
        actual: Option<StreamPosition>,
    },
    #[error("provider connection command id was used for a different operation")]
    CommandConflict,
    #[error("provider connection has been permanently revoked")]
    Revoked,
    #[error("provider connection registration was rejected: {0}")]
    Register(#[from] RegisterProviderConnectionError),
    #[error("provider connection activation was rejected: {0}")]
    Activate(#[from] ActivateProviderConnectionError),
    #[error("provider validation receipt expired before activation dispatch")]
    ReceiptExpired,
    #[error("provider connection revocation was rejected: {0}")]
    Revoke(#[from] RevokeProviderConnectionError),
    #[error("provider connection command produced an invalid transition")]
    Evolve(#[source] EvolveError),
    #[error("provider connection command requires a valid stream precondition")]
    UnsupportedPrecondition,
    #[error("provider connection command did not produce exactly one supported transition")]
    UnsupportedDecision,
    #[error("could not confirm the provider connection append; retry with the same command id")]
    Append(#[source] StreamStoreError),
}

impl ProviderConnectionManagement {
    /// Opens an already provisioned, protected stream from this JetStream context.
    pub async fn open(
        jetstream: Context,
        stream_name: &str,
        subject_prefix: &str,
    ) -> Result<Self, ProviderConnectionManagementError> {
        let stream = jetstream
            .get_stream(stream_name)
            .await
            .map_err(ProviderConnectionManagementError::Open)?;
        let publisher = ProtectedStreamPublisher {
            jetstream,
            stream_name: stream.cached_info().config.name.clone(),
        };
        let history = ProviderConnectionHistory::new(stream, subject_prefix)?;
        Ok(Self { history, publisher })
    }

    pub async fn read(
        &self,
        tenant: &TenantAccount,
        connection_id: &ProviderConnectionId,
    ) -> Result<ProviderConnectionSnapshot, ProviderConnectionManagementError> {
        let subject = self.history.subject(tenant, connection_id)?;
        let loaded = self.read_history(&subject, connection_id).await?;
        Ok(ProviderConnectionSnapshot {
            revision: loaded.position(),
            state: loaded.state,
        })
    }

    pub async fn register(
        &self,
        tenant: &TenantAccount,
        command_id: CommandId,
        command: RegisterProviderConnection,
    ) -> Result<StreamPosition, ProviderConnectionManagementError> {
        self.register_checked(tenant, command_id, command, std::future::ready(true))
            .await
    }

    /// Recheck the caller's exact registration grant after replay and before
    /// deciding a new transition or confirming an earlier delivery.
    pub async fn register_checked(
        &self,
        tenant: &TenantAccount,
        command_id: CommandId,
        command: RegisterProviderConnection,
        authorize: impl Future<Output = bool>,
    ) -> Result<StreamPosition, ProviderConnectionManagementError> {
        self.execute(tenant, command_id, None, None, &command, |_| authorize)
            .await
    }

    /// Appends activation using evidence already verified by trusted dispatch.
    pub async fn activate(
        &self,
        tenant: &TenantAccount,
        command_id: CommandId,
        expected_revision: StreamPosition,
        receipt_expires_at: SystemTime,
        command: ActivateProviderConnection,
    ) -> Result<StreamPosition, ProviderConnectionManagementError> {
        self.activate_checked(
            tenant,
            command_id,
            expected_revision,
            receipt_expires_at,
            command,
            |_| std::future::ready(true),
        )
        .await
    }

    /// Recheck the registered parent and live grant against the state used
    /// for activation or delivery confirmation. The deadline still applies
    /// after the asynchronous check for any new activation.
    pub async fn activate_checked<F: Future<Output = bool>>(
        &self,
        tenant: &TenantAccount,
        command_id: CommandId,
        expected_revision: StreamPosition,
        receipt_expires_at: SystemTime,
        command: ActivateProviderConnection,
        authorize: impl FnOnce(&ProviderConnectionState) -> F,
    ) -> Result<StreamPosition, ProviderConnectionManagementError> {
        self.execute(
            tenant,
            command_id,
            Some(expected_revision),
            Some(receipt_expires_at),
            &command,
            authorize,
        )
        .await
    }

    /// Confirms an activation already committed by this command. A matching
    /// reference proves the recorded outcome and grants no dispatch authority.
    pub async fn recover_activation(
        &self,
        tenant: &TenantAccount,
        connection_id: &ProviderConnectionId,
        command_id: CommandId,
        expected_revision: StreamPosition,
        validation_id: &ProviderValidationId,
    ) -> Result<Option<StreamPosition>, ProviderConnectionManagementError> {
        let subject = self.history.subject(tenant, connection_id)?;
        let history = self.read_history(&subject, connection_id).await?;
        let id = scoped_event_id(command_id, &subject);
        let Some((_, stored)) = find_delivery(&history, id, Some(expected_revision))? else {
            return Ok(None);
        };
        if stored.event.r#type != v1alpha1::ProviderConnectionActivated::FULL_NAME {
            return Err(ProviderConnectionManagementError::CommandConflict);
        }
        let activated = v1alpha1::ProviderConnectionActivated::decode_from_slice(&stored.event.content)
            .map_err(|_| ProviderConnectionManagementError::CommandConflict)?;
        if activated.validation.as_option() != Some(&v1alpha1::ProviderValidationRef::from(validation_id)) {
            return Err(ProviderConnectionManagementError::CommandConflict);
        }
        Ok(Some(stored.stream_position))
    }

    pub async fn revoke(
        &self,
        tenant: &TenantAccount,
        command_id: CommandId,
        expected_revision: StreamPosition,
        command: RevokeProviderConnection,
    ) -> Result<StreamPosition, ProviderConnectionManagementError> {
        self.revoke_checked(tenant, command_id, expected_revision, command, |_| {
            std::future::ready(true)
        })
        .await
    }

    /// Check the registered parent and live grant on the exact state used for
    /// revocation or delivery recovery. Callers must also authorize the target
    /// before reading its protected history.
    pub async fn revoke_checked<F: Future<Output = bool>>(
        &self,
        tenant: &TenantAccount,
        command_id: CommandId,
        expected_revision: StreamPosition,
        command: RevokeProviderConnection,
        authorize: impl FnOnce(&ProviderConnectionState) -> F,
    ) -> Result<StreamPosition, ProviderConnectionManagementError> {
        self.execute(tenant, command_id, Some(expected_revision), None, &command, authorize)
            .await
    }

    async fn execute<C, F: Future<Output = bool>>(
        &self,
        tenant: &TenantAccount,
        command_id: CommandId,
        expected: Option<StreamPosition>,
        not_after: Option<SystemTime>,
        command: &C,
        authorize: impl FnOnce(&ProviderConnectionState) -> F,
    ) -> Result<StreamPosition, ProviderConnectionManagementError>
    where
        C: Decider<
                StreamId = ProviderConnectionId,
                State = ProviderConnectionState,
                Event = v1alpha1::ProviderConnectionEvent,
            >,
        ProviderConnectionManagementError: From<C::DecideError>,
    {
        match (C::WRITE_PRECONDITION, expected) {
            (WritePrecondition::NoStream, None) | (WritePrecondition::StreamUnchanged, Some(_)) => {}
            _ => return Err(ProviderConnectionManagementError::UnsupportedPrecondition),
        }
        let connection_id = command.stream_id();
        let subject = self.history.subject(tenant, connection_id)?;
        let event_id = scoped_event_id(command_id, &subject);
        let history = self.read_history(&subject, connection_id).await?;
        if !authorize(&history.state).await {
            return Err(ProviderConnectionManagementError::Denied);
        }
        if let Some((preceding, stored)) = find_delivery(&history, event_id, expected)? {
            return confirm_delivery(preceding, stored, command);
        }
        if history.position() != expected {
            return Err(revision_conflict(expected, history.position()));
        }
        let event = decide_event(history.state, command, event_id)?;
        if not_after.is_some_and(|deadline| SystemTime::now() >= deadline) {
            return Err(ProviderConnectionManagementError::ReceiptExpired);
        }
        let append = append_stream(
            &self.publisher,
            subject.clone(),
            Some(expected.map_or(0, StreamPosition::as_u64)),
            &[event],
        )
        .await;
        match append {
            Ok(position) => Ok(position),
            Err(error) => {
                let Ok(history) = self.read_history(&subject, connection_id).await else {
                    return Err(ProviderConnectionManagementError::Append(error));
                };
                if let Some((preceding, stored)) = find_delivery(&history, event_id, expected)? {
                    return confirm_delivery(preceding, stored, command);
                }
                if matches!(error, StreamStoreError::WrongExpectedVersion) {
                    return Err(revision_conflict(expected, history.position()));
                }
                Err(ProviderConnectionManagementError::Append(error))
            }
        }
    }

    async fn read_history(
        &self,
        subject: &StreamSubject,
        connection_id: &ProviderConnectionId,
    ) -> Result<LoadedHistory, ProviderConnectionHistoryError> {
        match self.history.read_history(subject, connection_id).await {
            Err(ProviderConnectionHistoryError::Changed) => self.history.read_history(subject, connection_id).await,
            outcome => outcome,
        }
    }
}

fn scoped_event_id(command_id: CommandId, subject: &StreamSubject) -> EventId {
    // JetStream deduplicates event identities across the entire physical stream.
    let key = format!("provider-connection-transition:{}", subject.as_str());
    CommandId::derive(&command_id.as_uuid(), key.as_bytes()).event_id(0)
}

fn revision_conflict(
    expected: Option<StreamPosition>,
    actual: Option<StreamPosition>,
) -> ProviderConnectionManagementError {
    match (expected, actual) {
        (None, Some(_)) => ProviderConnectionManagementError::AlreadyRegistered,
        _ => ProviderConnectionManagementError::RevisionConflict { expected, actual },
    }
}

fn find_delivery(
    history: &LoadedHistory,
    event_id: EventId,
    expected: Option<StreamPosition>,
) -> Result<Option<(&[StreamEvent], &StreamEvent)>, ProviderConnectionManagementError> {
    let Some((index, stored)) = history
        .events
        .iter()
        .enumerate()
        .find(|(_, stored)| stored.event.id == event_id)
    else {
        return Ok(None);
    };
    let preceding = &history.events[..index];
    if preceding.last().map(|event| event.stream_position) != expected {
        return Err(ProviderConnectionManagementError::CommandConflict);
    }
    Ok(Some((preceding, stored)))
}

fn confirm_delivery<C>(
    preceding: &[StreamEvent],
    stored: &StreamEvent,
    command: &C,
) -> Result<StreamPosition, ProviderConnectionManagementError>
where
    C: Decider<
            StreamId = ProviderConnectionId,
            State = ProviderConnectionState,
            Event = v1alpha1::ProviderConnectionEvent,
        >,
    ProviderConnectionManagementError: From<C::DecideError>,
{
    let before = fold_events(command.stream_id(), preceding)?;
    let expected = decide_event(before, command, stored.event.id)
        .map_err(|_| ProviderConnectionManagementError::CommandConflict)?;
    if stored.event.r#type != expected.r#type || stored.event.content != expected.content {
        return Err(ProviderConnectionManagementError::CommandConflict);
    }
    Ok(stored.stream_position)
}

fn decide_event<C>(
    state: ProviderConnectionState,
    command: &C,
    event_id: EventId,
) -> Result<Event, ProviderConnectionManagementError>
where
    C: Decider<State = ProviderConnectionState, Event = v1alpha1::ProviderConnectionEvent>,
    ProviderConnectionManagementError: From<C::DecideError>,
{
    let (_, events) = evaluate_decision(state, command).map_err(|error| match error {
        DecisionError::AlreadyTerminal(ProviderConnectionOutcome::Revoked) => {
            ProviderConnectionManagementError::Revoked
        }
        DecisionError::Decide(source) => source.into(),
        DecisionError::Evolve(source) => ProviderConnectionManagementError::Evolve(source),
    })?;
    let mut events = events.into_vec();
    if events.len() != 1 {
        return Err(ProviderConnectionManagementError::UnsupportedDecision);
    }
    match events.pop().and_then(|event| event.event) {
        Some(Transition::Registered(registered)) => Ok(encoded(event_id, registered.as_ref())),
        Some(Transition::Activated(activated)) => Ok(encoded(event_id, activated.as_ref())),
        Some(Transition::Revoked(revoked)) => Ok(encoded(event_id, revoked.as_ref())),
        _ => Err(ProviderConnectionManagementError::UnsupportedDecision),
    }
}

fn encoded<T: Message + MessageName>(id: EventId, body: &T) -> Event {
    Event {
        id,
        r#type: T::FULL_NAME.to_owned(),
        content: body.encode_to_vec(),
        headers: Default::default(),
    }
}

#[derive(Clone)]
struct ProtectedStreamPublisher {
    jetstream: Context,
    stream_name: String,
}

impl JetStreamPublishMessage for ProtectedStreamPublisher {
    type AckFuture = PublishAckFuture;
    type PublishError = PublishError;

    async fn publish_message(&self, mut message: OutboundMessage) -> Result<PublishAckFuture, PublishError> {
        message
            .headers
            .get_or_insert_default()
            .insert(NATS_EXPECTED_STREAM, self.stream_name.as_str());
        self.jetstream.publish_message(message).await
    }
}

#[cfg(test)]
mod tests;
