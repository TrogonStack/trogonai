use std::convert::Infallible;
use std::future::Future;
use std::str::FromStr;

use buffa::MessageField;
use trogon_decider::{Active, Decider, Decision, Evolve, Terminal, TerminalCheck, WritePrecondition};
use trogon_decider_runtime::{CommandExecution, CommandId, ReadFrom, ReadStreamRequest, StreamAppend, StreamRead};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    CredentialResourceParent, credential_resource_parent,
};
use trogonai_credential_broker_proto::material::v1alpha1::{StaticCandidateReservation, static_candidate_reservation};
use trogonai_credential_broker_proto::v1alpha1::StaticCredentialKind;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialConnectionSubject, CredentialEstablished, CredentialKind, CredentialSubject, credential_subject,
};

use super::{StaticReservationKey, UnavailableStaticAuthority};
use crate::broker_credential_history::{CredentialHistoryEvent, CredentialHistoryStore, credential_history_stream_id};

#[derive(Clone, Debug, PartialEq)]
pub struct StaticCredentialHistoryWrite {
    pub request_key: StaticReservationKey,
    pub reservation: StaticCandidateReservation,
    pub kind: StaticCredentialKind,
    pub version: SecretVersionRef,
}

pub trait StaticCredentialHistory: Send + Sync {
    fn ensure_established(
        &self,
        write: StaticCredentialHistoryWrite,
    ) -> impl Future<Output = Result<(), StaticCredentialHistoryError>> + Send;
}

impl StaticCredentialHistory for UnavailableStaticAuthority {
    async fn ensure_established(
        &self,
        _write: StaticCredentialHistoryWrite,
    ) -> Result<(), StaticCredentialHistoryError> {
        Err(StaticCredentialHistoryError::Unavailable)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum StaticCredentialHistoryError {
    #[error("the credential history is unavailable")]
    Unavailable,
    #[error("the candidate credential already exists with different intent")]
    Conflict,
    #[error("the candidate credential history is malformed")]
    Integrity,
}

/// Writes `CredentialEstablished` into the existing protected credential
/// history stream. The event contains only the opaque candidate reference,
/// kind, subject and version.
#[derive(Clone)]
pub struct CredentialHistoryStaticCredentials<S> {
    history: CredentialHistoryStore<S>,
}

impl<S> CredentialHistoryStaticCredentials<S> {
    pub fn new(history: CredentialHistoryStore<S>) -> Self {
        Self { history }
    }
}

impl<S> StaticCredentialHistory for CredentialHistoryStaticCredentials<S>
where
    S: StreamRead<str> + StreamAppend<str>,
{
    async fn ensure_established(
        &self,
        write: StaticCredentialHistoryWrite,
    ) -> Result<(), StaticCredentialHistoryError> {
        let event = established_event(&write)?;
        let stream_id = credential_history_stream_id(self.history.resource_parent(), event_secret_ref(&event)?)
            .map_err(|_| StaticCredentialHistoryError::Integrity)?;
        if self.exists(&stream_id, &event).await? {
            return Ok(());
        }
        let command = EstablishStaticCredential {
            stream_id,
            event: event.clone(),
        };
        let command_id = command_id(&write.request_key)?;
        match CommandExecution::new(self.history.inner(), &command)
            .with_command_id(command_id)
            .execute()
            .await
        {
            Ok(_) => Ok(()),
            Err(_) => {
                if self.exists(&command.stream_id, &event).await? {
                    Ok(())
                } else {
                    Err(StaticCredentialHistoryError::Unavailable)
                }
            }
        }
    }
}

impl<S> CredentialHistoryStaticCredentials<S>
where
    S: StreamRead<str>,
{
    async fn exists(
        &self,
        stream_id: &str,
        expected: &CredentialEstablished,
    ) -> Result<bool, StaticCredentialHistoryError> {
        let response = self
            .history
            .inner()
            .read_stream(ReadStreamRequest {
                stream_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|_| StaticCredentialHistoryError::Unavailable)?;
        if let Some(event) = response.events.first() {
            let decoded = event
                .decode::<CredentialHistoryEvent>()
                .map_err(|_| StaticCredentialHistoryError::Integrity)?;
            let Some(decoded) = decoded else {
                return Err(StaticCredentialHistoryError::Integrity);
            };
            match decoded.as_proto().event.as_ref() {
                Some(trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::Established(
                    established,
                )) if established.as_ref() == expected => return Ok(true),
                _ => return Err(StaticCredentialHistoryError::Conflict),
            }
        }
        Ok(false)
    }
}

fn established_event(
    write: &StaticCredentialHistoryWrite,
) -> Result<CredentialEstablished, StaticCredentialHistoryError> {
    let connection = write
        .reservation
        .connection
        .as_option()
        .ok_or(StaticCredentialHistoryError::Integrity)?;
    let parent = connection
        .resource_parent
        .as_option()
        .cloned()
        .ok_or(StaticCredentialHistoryError::Integrity)?;
    let connection_id = connection
        .connection_id
        .as_option()
        .cloned()
        .ok_or(StaticCredentialHistoryError::Integrity)?;
    let candidate = write
        .reservation
        .candidate
        .as_option()
        .cloned()
        .ok_or(StaticCredentialHistoryError::Integrity)?;
    let action_parent = match write.reservation.action.as_ref() {
        Some(static_candidate_reservation::Action::Provision(intent)) => intent.parent.as_option(),
        Some(static_candidate_reservation::Action::Replace(intent)) => intent
            .resource
            .as_option()
            .and_then(|resource| resource.resource_parent.as_option()),
        None => None,
    };
    if write.version.secret.as_option() != Some(&candidate)
        || write.version.version != 1
        || connection.resource_parent.as_option() != Some(&parent)
        || action_parent != Some(&parent)
    {
        return Err(StaticCredentialHistoryError::Integrity);
    }
    let kind = match write.kind {
        StaticCredentialKind::ApiKey => CredentialKind::ConnectorApiKey,
        StaticCredentialKind::Basic => return Err(StaticCredentialHistoryError::Integrity),
        _ => return Err(StaticCredentialHistoryError::Integrity),
    };
    Ok(CredentialEstablished {
        secret_ref: MessageField::some(candidate),
        kind: kind.into(),
        subject: MessageField::some(CredentialSubject {
            subject: Some(credential_subject::Subject::ConnectionRef(Box::new(
                CredentialConnectionSubject {
                    resource_parent: MessageField::some(parent.clone()),
                    connection_id: MessageField::some(connection_id),
                },
            ))),
        }),
        secret_version_ref: MessageField::some(write.version.clone()),
        resource_parent: MessageField::some(CredentialResourceParent {
            scope: Some(credential_resource_parent::Scope::Project(Box::new(parent))),
        }),
    })
}

fn event_secret_ref(event: &CredentialEstablished) -> Result<&SecretRef, StaticCredentialHistoryError> {
    event
        .secret_ref
        .as_option()
        .ok_or(StaticCredentialHistoryError::Integrity)
}

fn command_id(key: &StaticReservationKey) -> Result<CommandId, StaticCredentialHistoryError> {
    let namespace = CommandId::from_str(ESTABLISH_NAMESPACE)
        .map_err(|_| StaticCredentialHistoryError::Integrity)?
        .as_uuid();
    Ok(CommandId::derive(&namespace, key.storage_key().as_bytes()))
}

#[derive(Clone, Default)]
struct EmptyStaticStream {
    any: bool,
}

impl Terminal for EmptyStaticStream {
    type Outcome = Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        // This creation check cannot establish when the credential's shared history ends.
        None
    }
}

impl Evolve<CredentialHistoryEvent> for EmptyStaticStream {
    type Error = StaticCredentialHistoryError;

    fn evolve(self, event: &CredentialHistoryEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        if state.any {
            return Err(StaticCredentialHistoryError::Conflict);
        }
        state.any = true;
        match event.as_proto().event.as_ref() {
            Some(trogonai_secrets_credentials_proto::v1alpha1::credential_event::Event::Established(_)) => Ok(state),
            _ => Err(StaticCredentialHistoryError::Conflict),
        }
    }
}

#[derive(Clone)]
struct EstablishStaticCredential {
    stream_id: String,
    event: CredentialEstablished,
}

impl Decider for EstablishStaticCredential {
    type StreamId = str;
    type State = EmptyStaticStream;
    type Event = CredentialHistoryEvent;
    type DecideError = StaticCredentialHistoryError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if state.any {
            return Err(StaticCredentialHistoryError::Conflict);
        }
        Ok(Decision::event(CredentialHistoryEvent::from(command.event.clone())))
    }
}

mod constants;
use constants::ESTABLISH_NAMESPACE;
