//! Write-once sealed commands for a pending generation. Only an authorized
//! Session append establishes a completed turn.

use std::time::Duration;

use async_nats::{
    HeaderMap,
    header::{NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, NATS_EXPECTED_STREAM, NATS_MESSAGE_ID},
    jetstream::{
        Context,
        stream::{LastRawMessageErrorKind, Stream},
    },
};
use async_trait::async_trait;
use buffa::MessageName;
use sha2::{Digest as _, Sha256};
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogon_decider_runtime::EventId;
use trogon_nats::jetstream::{PublishOutcome, publish_event};
use trogon_sealing::{
    EventType, LeaseForOpen, LeaseForSeal, LeasedOpener, LeasedSealer, NatsMessageId, SealedEnvelope, SealingContext,
    StoredSubject, StreamName, TenantId,
};
use trogon_session_store::{
    MAX_SEALED_SESSION_FACT_BYTES, MAX_SESSION_FACT_PLAINTEXT_BYTES, SessionError, SessionKey, wire,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{GrantError, TenantAccount, invocations::check_history};

pub const PRIMARY_COMPLETIONS_STREAM: &str = "PROVIDER_PRIMARY_COMPLETIONS";
const FILTER_SUFFIX: &str = ".model_access.v1.primary_completion.*.*";

/// JetStream requires a literal first token on acknowledged streams.
pub fn primary_completion_subjects(tenant: &TenantAccount) -> String {
    format!("{tenant}{FILTER_SUFFIX}")
}

fn check(info: &async_nats::jetstream::stream::Info, tenant: &TenantAccount) -> Result<(), GrantError> {
    check_history(info, PRIMARY_COMPLETIONS_STREAM, |subjects| {
        subjects.contains(&primary_completion_subjects(tenant))
            && subjects.iter().all(|subject| {
                subject
                    .strip_suffix(FILTER_SUFFIX)
                    .is_some_and(|account| TenantAccount::parse(account).is_ok())
            })
    })
}
const KIND: &str = wire::CompleteAssistantMessage::FULL_NAME;

/// A separate protected stream for encrypted completion commands. Its key
/// authority must remain available across host replacements.
pub struct PrimaryCompletionJournal {
    tenant: TenantAccount,
    context: Context,
    stream: Stream,
    codec: Box<dyn Envelope>,
}

pub(super) struct Scope {
    pub key: SessionKey,
    pub invocation: Uuid,
    pub event: EventId,
}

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

impl PrimaryCompletionJournal {
    /// Bind to an existing stream. Never replace lost history during startup.
    pub async fn open(
        context: &Context,
        tenant: TenantAccount,
        authority: std::sync::Arc<impl LeaseForSeal + LeaseForOpen>,
    ) -> Result<Self, GrantError> {
        let stream = context
            .get_stream(PRIMARY_COMPLETIONS_STREAM)
            .await
            .map_err(|_| GrantError::Unavailable)?;
        check(stream.cached_info(), &tenant)?;
        Ok(Self {
            tenant,
            stream,
            context: context.clone(),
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
        check(&info, &self.tenant).map_err(|_| SessionError::UnsupportedHistory)
    }

    fn subject(&self, scope: &Scope) -> String {
        let session = hex::encode(Sha256::digest(scope.key.subject().as_bytes()));
        format!(
            "{}.model_access.v1.primary_completion.{session}.{}",
            self.tenant, scope.invocation
        )
    }

    fn sealing_context(&self, subject: &str, scope: &Scope) -> Result<SealingContext, SessionError> {
        Ok(SealingContext::stream_event(
            TenantId::new(self.tenant.as_str()).map_err(|_| SessionError::InvalidKey)?,
            StreamName::new(PRIMARY_COMPLETIONS_STREAM).map_err(|_| SessionError::InvalidKey)?,
            StoredSubject::new(subject).map_err(|_| SessionError::InvalidKey)?,
            NatsMessageId::new(scope.event.to_string()).map_err(|_| SessionError::InvalidKey)?,
            EventType::new(KIND).map_err(|_| SessionError::InvalidKey)?,
        ))
    }

    pub(super) async fn read(&self, scope: &Scope) -> Result<Option<Zeroizing<Vec<u8>>>, SessionError> {
        self.current().await?;
        let subject = self.subject(scope);
        let record = self.stream.get_last_raw_message_by_subject(&subject).await;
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
            .eq([scope.event.to_string().as_str()])
            || !message
                .headers
                .get_all(TROGON_EVENT_TYPE)
                .map(|v| v.as_str())
                .eq([KIND])
        {
            return Err(SessionError::SourceChanged);
        }
        let context = self.sealing_context(&subject, scope)?;
        let bytes = self.codec.decrypt(&context, &message.payload).await?;
        if bytes.len() > MAX_SESSION_FACT_PLAINTEXT_BYTES {
            return Err(SessionError::Limit);
        }
        Ok(Some(bytes))
    }

    pub(super) async fn stage(&self, scope: &Scope, command: &[u8]) -> Result<(), SessionError> {
        if command.len() > MAX_SESSION_FACT_PLAINTEXT_BYTES {
            return Err(SessionError::Limit);
        }
        let subject = self.subject(scope);
        let context = self.sealing_context(&subject, scope)?;
        let envelope = self.codec.encrypt(&context, command).await?;
        if envelope.len() > MAX_SEALED_SESSION_FACT_BYTES {
            return Err(SessionError::Limit);
        }
        self.current().await?;
        let mut headers = HeaderMap::new();
        headers.insert(NATS_MESSAGE_ID, scope.event.to_string());
        headers.insert(TROGON_EVENT_TYPE, KIND);
        headers.insert(NATS_EXPECTED_STREAM, PRIMARY_COMPLETIONS_STREAM);
        headers.insert(NATS_EXPECTED_LAST_SUBJECT_SEQUENCE, "0");
        let result = publish_event(&self.context, subject, headers, envelope.into(), Duration::from_secs(5)).await;
        if matches!(result, PublishOutcome::Published(ack) if ack.stream == PRIMARY_COMPLETIONS_STREAM && ack.sequence > 0 && !ack.duplicate)
        {
            return self.current().await;
        }
        // A lost acknowledgement can only be reconciled against the exact
        // original command. Resealing the same command produces different bytes.
        match self.read(scope).await? {
            Some(stored) if stored.as_slice() == command => Ok(()),
            Some(_) => Err(SessionError::AssistantMessageConflict),
            None => Err(SessionError::AppendUnknown),
        }
    }
}
