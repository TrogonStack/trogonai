//! Shared seal/open and write-once JetStream helpers for protected Session journals.

use async_nats::{
    HeaderMap,
    header::{NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, NATS_EXPECTED_STREAM, NATS_MESSAGE_ID},
    jetstream::{
        Context,
        stream::{LastRawMessageErrorKind, Stream},
    },
};
use async_trait::async_trait;
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogon_nats::jetstream::{PublishOutcome, publish_event};
use trogon_sealing::{
    EventType, LeaseForOpen, LeaseForSeal, LeasedOpener, LeasedSealer, NatsMessageId, SealedEnvelope, SealingContext,
    StoredSubject, StreamName, TenantId,
};
use trogon_session_store::{MAX_SEALED_SESSION_FACT_BYTES, SessionError};
use zeroize::Zeroizing;

use super::super::{GrantError, TenantAccount, invocations::check_history};

use super::super::constants::ACK_TIMEOUT;

// Keep the deployment lease types out of host operations.
#[async_trait]
trait Envelope: Send + Sync {
    async fn encrypt(&self, context: &SealingContext, command: &[u8]) -> Result<Vec<u8>, SessionError>;
    async fn decrypt(&self, context: &SealingContext, envelope: &[u8]) -> Result<Zeroizing<Vec<u8>>, SessionError>;
}

#[async_trait]
impl<A: LeaseForSeal + LeaseForOpen> Envelope for std::sync::Arc<A> {
    async fn encrypt(&self, context: &SealingContext, command: &[u8]) -> Result<Vec<u8>, SessionError> {
        let envelope = LeasedSealer::new(self.clone())
            .seal_envelope(context, command)
            .await
            .map_err(|e| SessionError::Authentication(Box::new(e)))?;
        Ok(envelope.encode())
    }

    async fn decrypt(&self, context: &SealingContext, envelope: &[u8]) -> Result<Zeroizing<Vec<u8>>, SessionError> {
        let envelope = SealedEnvelope::decode(envelope).map_err(|_| SessionError::MalformedWire)?;
        LeasedOpener::new(self.clone())
            .open_envelope(&envelope, context)
            .await
            .map_err(|e| SessionError::Authentication(Box::new(e)))
    }
}

pub(super) struct JournalProfile {
    pub stream: &'static str,
    pub kind: &'static str,
    pub suffix: &'static str,
    pub max_plaintext: usize,
}

impl JournalProfile {
    pub(super) fn check(
        &self,
        info: &async_nats::jetstream::stream::Info,
        tenant: &TenantAccount,
    ) -> Result<(), GrantError> {
        check_history(info, self.stream, |configured| {
            configured.contains(&format!("{tenant}{}", self.suffix))
                && configured.iter().all(|subject| {
                    subject
                        .strip_suffix(self.suffix)
                        .is_some_and(|account| TenantAccount::parse(account).is_ok())
                })
        })
    }
}

pub(super) struct WriteOnceJournal {
    pub(super) tenant: TenantAccount,
    context: Context,
    stream: Stream,
    profile: JournalProfile,
    codec: Box<dyn Envelope>,
}

impl WriteOnceJournal {
    pub(super) async fn open(
        context: &Context,
        tenant: TenantAccount,
        profile: JournalProfile,
        authority: std::sync::Arc<impl LeaseForSeal + LeaseForOpen>,
    ) -> Result<Self, GrantError> {
        let stream = context
            .get_stream(profile.stream)
            .await
            .map_err(|_| GrantError::Unavailable)?;
        profile.check(stream.cached_info(), &tenant)?;
        Ok(Self {
            tenant,
            stream,
            context: context.clone(),
            profile,
            codec: Box::new(authority),
        })
    }

    pub(super) fn belongs_to(&self, tenant: &TenantAccount) -> bool {
        &self.tenant == tenant
    }

    pub(super) async fn current(&self) -> Result<(), SessionError> {
        let info = self.stream.get_info().await.map_err(|_| SessionError::AppendUnknown)?;
        if info.created != self.stream.cached_info().created {
            return Err(SessionError::SourceChanged);
        }
        self.profile
            .check(&info, &self.tenant)
            .map_err(|_| SessionError::UnsupportedHistory)
    }

    fn sealing_context(&self, subject: &str, message_id: &str) -> Result<SealingContext, SessionError> {
        Ok(SealingContext::stream_event(
            TenantId::new(self.tenant.as_str()).map_err(|_| SessionError::InvalidKey)?,
            StreamName::new(self.profile.stream).map_err(|_| SessionError::InvalidKey)?,
            StoredSubject::new(subject).map_err(|_| SessionError::InvalidKey)?,
            NatsMessageId::new(message_id).map_err(|_| SessionError::InvalidKey)?,
            EventType::new(self.profile.kind).map_err(|_| SessionError::InvalidKey)?,
        ))
    }

    pub(super) async fn read(
        &self,
        subject: &str,
        message_id: &str,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, SessionError> {
        self.current().await?;
        let record = self.stream.get_last_raw_message_by_subject(subject).await;
        self.current().await?;
        let message = match record {
            Ok(message) => message,
            Err(error) if error.kind() == LastRawMessageErrorKind::NoMessageFound => return Ok(None),
            Err(_) => return Err(SessionError::AppendUnknown),
        };
        if message.subject.as_str() != subject || message.payload.len() > MAX_SEALED_SESSION_FACT_BYTES {
            return Err(SessionError::UnsupportedHistory);
        }
        if !message
            .headers
            .get_all(NATS_MESSAGE_ID)
            .map(|v| v.as_str())
            .eq([message_id])
            || !message
                .headers
                .get_all(TROGON_EVENT_TYPE)
                .map(|v| v.as_str())
                .eq([self.profile.kind])
        {
            return Err(SessionError::SourceChanged);
        }
        let context = self.sealing_context(subject, message_id)?;
        let bytes = self.codec.decrypt(&context, &message.payload).await?;
        if bytes.len() > self.profile.max_plaintext {
            return Err(SessionError::Limit);
        }
        Ok(Some(bytes))
    }

    pub(super) async fn stage(&self, subject: &str, message_id: &str, command: &[u8]) -> Result<(), SessionError> {
        if command.len() > self.profile.max_plaintext {
            return Err(SessionError::Limit);
        }
        let context = self.sealing_context(subject, message_id)?;
        let envelope = self.codec.encrypt(&context, command).await?;
        if envelope.len() > MAX_SEALED_SESSION_FACT_BYTES {
            return Err(SessionError::Limit);
        }
        self.current().await?;
        let mut headers = HeaderMap::new();
        headers.insert(NATS_MESSAGE_ID, message_id);
        headers.insert(TROGON_EVENT_TYPE, self.profile.kind);
        headers.insert(NATS_EXPECTED_STREAM, self.profile.stream);
        headers.insert(NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, "0");
        let result = publish_event(&self.context, subject.to_owned(), headers, envelope.into(), ACK_TIMEOUT).await;
        if matches!(
            result,
            PublishOutcome::Published(ack)
                if ack.stream == self.profile.stream && ack.sequence > 0 && !ack.duplicate
        ) {
            return self.current().await;
        }
        // A lost acknowledgement can only be reconciled against the exact
        // original command. Resealing the same command produces different bytes.
        match self.read(subject, message_id).await? {
            Some(stored) if stored.as_slice() == command => Ok(()),
            Some(_) => Err(SessionError::AssistantMessageConflict),
            None => Err(SessionError::AppendUnknown),
        }
    }
}
