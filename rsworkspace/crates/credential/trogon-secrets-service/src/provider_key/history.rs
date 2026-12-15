use async_nats::header::NATS_EXPECTED_STREAM;
use async_nats::jetstream::{
    Context,
    context::{PublishAckFuture, PublishError},
    message::OutboundMessage,
    stream::Stream,
};
use trogon_credential_aggregate::{
    ActivateCredentialWrite, CREDENTIAL_EVENT_SUBJECT_PREFIX, CredentialState, RequestCredentialWrite,
    credential_event_subject, proto::active_credential_ref,
};
use trogon_credential_domain::{AuditCorrelationId, CredentialRef, CredentialVersion};
use trogon_decider::evaluate_decision;
use trogon_decider_nats::{StreamStoreError, StreamSubject, append_stream, require_protected_history};
use trogon_decider_runtime::{CommandId, Event, EventEncode, EventId, EventType, StreamPosition};
use trogon_nats::jetstream::JetStreamPublishMessage;
use trogon_secret_store::{SecretStoreCreate, SecretStoreMetadata};
use trogon_std::SecretString;
use trogonai_proto::gateway::credentials::{CredentialStateSnapshotCase, v1};

use super::{Error, plan::Authorized};
use crate::{CredentialStateRead, JetStreamCredentialStates};

#[derive(Clone)]
pub(super) struct History {
    context: Context,
    stream: Stream,
}

impl History {
    pub(super) async fn open(context: Context, name: &str) -> Result<Self, Error> {
        let stream = context.get_stream(name).await.map_err(|_| Error::History)?;
        let config = &stream.cached_info().config;
        require_protected_history(config).map_err(|_| Error::History)?;
        if config.name != name
            || config.subjects != [format!("{CREDENTIAL_EVENT_SUBJECT_PREFIX}.>")]
            || config.mirror.is_some()
            || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
            || config.republish.is_some()
        {
            return Err(Error::History);
        }
        Ok(Self { context, stream })
    }

    /// A fresh slot can be claimed once. Only the process that won the append and
    /// received a positive create acknowledgement may decide activation.
    pub(super) async fn enroll(
        &self,
        slot: &Authorized,
        store: &(impl SecretStoreCreate + SecretStoreMetadata),
        value: SecretString,
    ) -> Result<(), Error> {
        self.enroll_checked(slot, store, value, || async { Ok(()) }).await
    }

    pub(super) async fn enroll_checked<F>(
        &self,
        slot: &Authorized,
        store: &(impl SecretStoreCreate + SecretStoreMetadata),
        value: SecretString,
        check: impl Fn() -> F + Send,
    ) -> Result<(), Error>
    where
        F: std::future::Future<Output = Result<(), Error>> + Send,
    {
        let identity = &slot.identity;
        let subject = credential_event_subject(&identity.key()).map_err(|_| Error::Plan)?;
        let command = identity
            .id()
            .to_string()
            .parse::<CommandId>()
            .map_err(|_| Error::Plan)?;
        let correlation = AuditCorrelationId::new(command.to_string()).map_err(|_| Error::Plan)?;
        let request = RequestCredentialWrite::new(identity.clone());
        let (pending, events) = evaluate_decision(CredentialState::default(), &request).map_err(|_| Error::Plan)?;
        let position = self
            .append(subject.clone(), 0, command.event_id(0), events.into_vec())
            .await?;
        // Withdrawal after reservation leaves a pending slot for the custodian.
        check().await?;
        let created = store
            .create(identity.clone(), value, &correlation)
            .await
            .map_err(|_| Error::Unconfirmed)?;
        if created != CredentialRef::new(identity.clone(), CredentialVersion::initial()) {
            return Err(Error::Unconfirmed);
        }
        let metadata = store.metadata(&created).await.map_err(|_| Error::Unconfirmed)?;
        if metadata.reference() != &created {
            return Err(Error::Unconfirmed);
        }
        check().await?;
        let activate = ActivateCredentialWrite::new(metadata);
        let (_, events) = evaluate_decision(pending, &activate).map_err(|_| Error::Unconfirmed)?;
        self.append(subject, position.as_u64(), command.event_id(1), events.into_vec())
            .await?;
        Ok(())
    }

    async fn append(
        &self,
        subject: StreamSubject,
        expected: u64,
        id: EventId,
        events: Vec<v1::CredentialEvent>,
    ) -> Result<StreamPosition, Error> {
        let [transition] = events.as_slice() else {
            return Err(Error::Unconfirmed);
        };
        let event = Event {
            id,
            r#type: transition.event_type().map_err(|_| Error::Unconfirmed)?.to_owned(),
            content: transition.encode().map_err(|_| Error::Unconfirmed)?,
            headers: Default::default(),
        };
        append_stream(self, subject, Some(expected), &[event])
            .await
            .map_err(|error| match error {
                StreamStoreError::WrongExpectedVersion if expected == 0 => Error::Occupied,
                _ => Error::Unconfirmed,
            })
    }

    pub(super) async fn active_entry(&self, slot: &Authorized) -> Result<String, Error> {
        self.enrollment(slot).await?.ok_or(Error::Inactive)
    }

    pub(super) async fn enrollment(&self, slot: &Authorized) -> Result<Option<String>, Error> {
        let Some(state) = JetStreamCredentialStates::new(self.stream.clone())
            .read(&slot.identity.key())
            .await
            .map_err(|_| Error::History)?
        else {
            return Ok(None);
        };
        let Some(CredentialStateSnapshotCase::Active(active)) = state.state.as_ref() else {
            return Err(Error::Inactive);
        };
        let stored = active_credential_ref(active).map_err(|_| Error::Inactive)?;
        if stored != CredentialRef::new(slot.identity.clone(), CredentialVersion::initial()) {
            return Err(Error::Inactive);
        }
        Ok(Some(slot.entry()))
    }
}

impl JetStreamPublishMessage for History {
    type AckFuture = PublishAckFuture;
    type PublishError = PublishError;

    async fn publish_message(&self, mut message: OutboundMessage) -> Result<PublishAckFuture, PublishError> {
        message
            .headers
            .get_or_insert_default()
            .insert(NATS_EXPECTED_STREAM, self.stream.cached_info().config.name.as_str());
        self.context.publish_message(message).await
    }
}
