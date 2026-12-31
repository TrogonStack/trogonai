//! Each static slot has one reservation and, after confirmed creation, one activation.
use async_nats::header::NATS_EXPECTED_STREAM;
use async_nats::jetstream::{
    Context,
    context::{PublishAckFuture, PublishError},
    message::OutboundMessage,
    stream::{Info, Stream},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use buffa::{Message, MessageName};
use trogon_credential_domain::{AuditCorrelationId, CredentialKey, CredentialVersion};
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, append_stream, read_subject_stream_bounded, require_protected_history,
    subject_current_position,
};
use trogon_decider_runtime::{CommandId, Event, StreamEvent, StreamPosition};
use trogon_nats::jetstream::JetStreamPublishMessage;
use trogon_secret_store::StaticSecretStore;
use trogon_std::SecretString;
use trogonai_proto::model_access::provider_credentials::v1alpha1::{
    ProviderCredentialActivated, ProviderCredentialWriteRequested,
};

use super::constants::{STREAM, SUBJECTS};
use super::{
    Error,
    plan::{Authorized, SlotOrigin},
};
use crate::TenantAccount;

/// Protected Model Access history shared by custody enrollment and release.
#[derive(Clone)]
pub struct History {
    context: Context,
    stream: Stream,
}

enum State {
    Missing,
    Pending,
    Active,
}

struct SlotEvents {
    tenant: TenantAccount,
    key: CredentialKey,
    command: CommandId,
    subject: StreamSubject,
    correlation: AuditCorrelationId,
    activated: Event,
}

impl SlotEvents {
    fn new(account: &TenantAccount, key: &CredentialKey) -> Result<Self, Error> {
        let owner_id = key.owner_id().as_str().to_owned();
        let credential_id = key.credential_id().to_string();
        let tenant = account.as_str().to_owned();
        let subject = StreamSubject::new(format!(
            "model-access.events.credentials.{}.{credential_id}",
            URL_SAFE_NO_PAD.encode(owner_id.as_bytes()),
        ))
        .map_err(|_| Error::Plan)?;
        let command = credential_id.parse::<CommandId>().map_err(|_| Error::Plan)?;
        let correlation = AuditCorrelationId::new(command.to_string()).map_err(|_| Error::Plan)?;
        let activated = Event {
            id: command.event_id(1),
            r#type: ProviderCredentialActivated::FULL_NAME.to_owned(),
            content: ProviderCredentialActivated {
                owner_id,
                credential_id,
                tenant,
                version: CredentialVersion::initial().get(),
            }
            .encode_to_vec(),
            headers: Default::default(),
        };
        Ok(Self {
            tenant: account.clone(),
            key: key.clone(),
            command,
            subject,
            correlation,
            activated,
        })
    }

    /// The reservation. `origin` is absent only on slots reserved before the
    /// event recorded what the credential id was derived from.
    fn requested(&self, origin: Option<&SlotOrigin>) -> Event {
        Event {
            id: self.command.event_id(0),
            r#type: ProviderCredentialWriteRequested::FULL_NAME.to_owned(),
            content: ProviderCredentialWriteRequested {
                owner_id: self.key.owner_id().as_str().to_owned(),
                credential_id: self.key.credential_id().to_string(),
                tenant: self.tenant.as_str().to_owned(),
                identity_version: origin.map(|_| SlotOrigin::IDENTITY_VERSION.into()),
                provider_id: origin.map(|origin| origin.provider_id.clone()),
                base_url: origin.map(|origin| origin.base_url.clone()),
                secret_ref: origin.map(|origin| origin.secret_ref.clone()),
            }
            .encode_to_vec(),
            headers: Default::default(),
        }
    }

    /// Whether `event` reserves this slot. A recorded origin has to derive the
    /// slot's own credential id.
    fn reserves(&self, event: &Event) -> bool {
        if *event == self.requested(None) {
            return true;
        }
        let Ok(recorded) = ProviderCredentialWriteRequested::decode_from_slice(&event.content) else {
            return false;
        };
        let (Some(provider_id), Some(base_url), Some(secret_ref)) =
            (recorded.provider_id, recorded.base_url, recorded.secret_ref)
        else {
            return false;
        };
        let origin = SlotOrigin {
            provider_id,
            base_url,
            secret_ref,
        };
        *event == self.requested(Some(&origin))
            && origin
                .credential_id(&self.tenant, self.key.owner_id())
                .is_ok_and(|id| id == *self.key.credential_id())
    }

    // Each event has one canonical encoding for a given slot and origin. Compare
    // the full envelopes to reject foreign identities, versions and extra fields.
    fn fold(&self, events: &[StreamEvent]) -> Result<State, Error> {
        match events {
            [request] if self.reserves(&request.event) => Ok(State::Pending),
            [request, activation]
                if self.reserves(&request.event)
                    && activation.event == self.activated
                    && request.stream_position < activation.stream_position =>
            {
                Ok(State::Active)
            }
            _ => Err(Error::History),
        }
    }
}

fn verify(info: &Info) -> Result<(), Error> {
    let config = &info.config;
    require_protected_history(config).map_err(|_| Error::History)?;
    if config.name != STREAM
        || config.subjects != [SUBJECTS]
        || config.mirror.is_some()
        || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
        || config.republish.is_some()
        || info.state.messages != info.state.last_sequence
    {
        return Err(Error::History);
    }
    Ok(())
}

impl History {
    /// Open an existing protected stream provisioned by the deployment.
    pub async fn open(context: Context) -> Result<Self, Error> {
        let stream = context.get_stream(STREAM).await.map_err(|_| Error::History)?;
        verify(stream.cached_info())?;
        Ok(Self { context, stream })
    }

    async fn verify_current(&self) -> Result<(), Error> {
        let info = self.stream.get_info().await.map_err(|_| Error::History)?;
        if info.created != self.stream.cached_info().created {
            return Err(Error::History);
        }
        verify(&info)
    }

    /// Only the process that won the reservation and received a positive
    /// create acknowledgement may activate the slot.
    pub(super) async fn enroll(
        &self,
        slot: &Authorized,
        store: &impl StaticSecretStore,
        value: SecretString,
    ) -> Result<(), Error> {
        self.enroll_checked(slot, store, value, || async { Ok(()) }).await
    }

    pub(super) async fn enroll_checked<F>(
        &self,
        slot: &Authorized,
        store: &impl StaticSecretStore,
        value: SecretString,
        check: impl Fn() -> F + Send,
    ) -> Result<(), Error>
    where
        F: std::future::Future<Output = Result<(), Error>> + Send,
    {
        let events = SlotEvents::new(&slot.tenant, &slot.key)?;
        let position = self
            .append(events.subject.clone(), 0, events.requested(Some(&slot.origin())))
            .await?;
        // Withdrawal after reservation leaves a pending slot for the custodian.
        check().await?;
        let created = store
            .create_static(&slot.key, value, &events.correlation)
            .await
            .map_err(|_| Error::Unconfirmed)?;
        if created != CredentialVersion::initial()
            || store.static_version(&slot.key).await.map_err(|_| Error::Unconfirmed)? != created
        {
            return Err(Error::Unconfirmed);
        }
        check().await?;
        self.append(events.subject, position.as_u64(), events.activated).await?;
        Ok(())
    }

    async fn append(&self, subject: StreamSubject, expected: u64, event: Event) -> Result<StreamPosition, Error> {
        self.verify_current().await?;
        append_stream(self, subject, Some(expected), &[event])
            .await
            .map_err(|error| match error {
                StreamStoreError::WrongExpectedVersion if expected == 0 => Error::Occupied,
                _ => Error::Unconfirmed,
            })
    }

    async fn read(&self, tenant: &TenantAccount, key: &CredentialKey) -> Result<State, Error> {
        let slot = SlotEvents::new(tenant, key)?;
        self.verify_current().await?;
        let subject = &slot.subject;
        let position = subject_current_position(&self.stream, subject)
            .await
            .map_err(|_| Error::History)?;
        let state = if let Some(bound) = position {
            let events =
                read_subject_stream_bounded(&self.stream, subject.as_str(), subject.as_str(), 1, bound.as_u64(), 3)
                    .await
                    .map_err(|_| Error::History)?;
            if events.last().map(|event| event.stream_position) != Some(bound) {
                return Err(Error::History);
            }
            slot.fold(&events)?
        } else {
            State::Missing
        };
        if subject_current_position(&self.stream, subject)
            .await
            .map_err(|_| Error::History)?
            != position
        {
            return Err(Error::History);
        }
        self.verify_current().await?;
        Ok(state)
    }

    pub(crate) async fn active_version(
        &self,
        tenant: &TenantAccount,
        key: &CredentialKey,
    ) -> Result<Option<CredentialVersion>, Error> {
        Ok(match self.read(tenant, key).await? {
            State::Missing | State::Pending => None,
            State::Active => Some(CredentialVersion::initial()),
        })
    }

    pub(super) async fn active_entry(&self, slot: &Authorized) -> Result<String, Error> {
        self.enrollment(slot).await?.ok_or(Error::Inactive)
    }

    pub(super) async fn enrollment(&self, slot: &Authorized) -> Result<Option<String>, Error> {
        match self.read(&slot.tenant, &slot.key).await? {
            State::Missing => Ok(None),
            State::Pending => Err(Error::Inactive),
            State::Active => slot.entry().map(Some),
        }
    }
}

#[async_trait::async_trait]
impl crate::StaticCredentialVersions for History {
    async fn confirmed_version(
        &self,
        tenant: &TenantAccount,
        key: &CredentialKey,
    ) -> Result<Option<CredentialVersion>, crate::CredentialStateReadError> {
        self.active_version(tenant, key)
            .await
            .map_err(|_| crate::CredentialStateReadError::Unavailable {
                message: "provider credential history could not be confirmed".into(),
            })
    }
}

impl JetStreamPublishMessage for History {
    type AckFuture = PublishAckFuture;
    type PublishError = PublishError;

    async fn publish_message(&self, mut message: OutboundMessage) -> Result<PublishAckFuture, PublishError> {
        message
            .headers
            .get_or_insert_default()
            .insert(NATS_EXPECTED_STREAM, STREAM);
        self.context.publish_message(message).await
    }
}

#[cfg(test)]
mod tests;
