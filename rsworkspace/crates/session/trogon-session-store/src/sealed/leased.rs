//! Session fact codec over shared ADR 0083 sealing leases.
//!
//! The deployment supplies a lease authority scoped to the Session stream.
//! Envelopes remain readable by [`super::SealedSessionFactCodec`].

use std::error::Error;
use std::sync::Arc;

use trogon_decider_runtime::EventId;
use trogon_sealing::{
    EnvelopeDecodeError, EnvelopeError, EventType, LeaseForOpen, LeaseForSeal, LeasedOpenError, LeasedOpener,
    LeasedSealError, LeasedSealer, NatsMessageId, OpenError, SealError, SealedEnvelope, SealingContext, ShareWraps,
    StoredSubject, StreamName, TenantId,
};

use super::constants::{MAX_CONTEXT_TEXT_BYTES, MAX_WRAPPED_DEK_BYTES, MAX_WRAPPING_KEYS};
use super::{MAX_SEALED_SESSION_FACT_BYTES, MAX_SESSION_FACT_PLAINTEXT_BYTES, SessionSealingConfigError};
use crate::{SessionFactCodec, SessionKey};

#[cfg(test)]
mod tests;

#[derive(Debug, thiserror::Error)]
pub enum LeasedSessionFactCodecError<E>
where
    E: Error + Send + Sync + 'static,
{
    #[error("Session sealing lease is unavailable")]
    Authority(#[source] E),
    #[error("Session fact envelope is malformed")]
    MalformedEnvelope,
    #[error("Session fact envelope format is unsupported")]
    UnsupportedFormat,
    #[error("Session fact envelope does not match its Session context")]
    ContextMismatch,
    #[error("Session fact exceeds the bounded lifecycle profile")]
    TooLarge,
    #[error("Session fact authentication failed")]
    Authentication,
    #[error("Session sealing lease does not cover the requested context")]
    InvalidLease,
    #[error("Session fact sealing context is invalid")]
    InvalidContext,
}

#[derive(Clone)]
pub struct LeasedSessionFactCodec<A> {
    authority: Arc<A>,
    tenant: TenantId,
    stream_name: StreamName,
}

impl<A> LeasedSessionFactCodec<A> {
    pub fn new(
        authority: A,
        tenant: impl Into<String>,
        stream_name: impl Into<String>,
    ) -> Result<Self, SessionSealingConfigError> {
        let tenant = tenant.into();
        let stream_name = stream_name.into();
        if !super::is_account_public_key(&tenant) {
            return Err(SessionSealingConfigError::InvalidTenant);
        }
        if !super::is_stream_name(&stream_name) {
            return Err(SessionSealingConfigError::InvalidStream);
        }
        let tenant = TenantId::new(tenant).map_err(|_| SessionSealingConfigError::InvalidTenant)?;
        let stream_name = StreamName::new(stream_name).map_err(|_| SessionSealingConfigError::InvalidStream)?;
        Ok(Self {
            authority: Arc::new(authority),
            tenant,
            stream_name,
        })
    }

    pub fn authority(&self) -> &A {
        &self.authority
    }

    pub fn tenant(&self) -> &TenantId {
        &self.tenant
    }

    pub fn stream_name(&self) -> &StreamName {
        &self.stream_name
    }

    fn sealing_context(
        &self,
        key: &SessionKey,
        event_id: EventId,
        event_type: &str,
    ) -> Result<SealingContext, LeasedSessionFactCodecError<<A as LeaseForSeal>::Error>>
    where
        A: LeaseForSeal,
    {
        if event_type.len() > MAX_CONTEXT_TEXT_BYTES {
            return Err(LeasedSessionFactCodecError::InvalidContext);
        }
        let subject = StoredSubject::new(key.subject()).map_err(|_| LeasedSessionFactCodecError::InvalidContext)?;
        let msg_id =
            NatsMessageId::new(event_id.to_string()).map_err(|_| LeasedSessionFactCodecError::InvalidContext)?;
        let event_type = EventType::new(event_type).map_err(|_| LeasedSessionFactCodecError::InvalidContext)?;
        Ok(SealingContext::stream_event(
            self.tenant.clone(),
            self.stream_name.clone(),
            subject,
            msg_id,
            event_type,
        ))
    }

    fn validate_wraps(wraps: &ShareWraps) -> Result<(), LeasedSessionFactCodecError<<A as LeaseForSeal>::Error>>
    where
        A: LeaseForSeal,
    {
        let wraps = wraps.as_slice();
        if wraps.is_empty()
            || wraps.len() > MAX_WRAPPING_KEYS
            || wraps.iter().any(|wrap| {
                wrap.wrapped_dek().as_bytes().len() > MAX_WRAPPED_DEK_BYTES
                    || wrap.kek_ref().as_str().len() > MAX_CONTEXT_TEXT_BYTES
            })
            || wraps
                .iter()
                .enumerate()
                .any(|(index, wrap)| wraps[..index].iter().any(|prior| prior.kek_ref() == wrap.kek_ref()))
        {
            return Err(LeasedSessionFactCodecError::MalformedEnvelope);
        }
        Ok(())
    }
}

impl<A> SessionFactCodec for LeasedSessionFactCodec<A>
where
    A: LeaseForSeal + LeaseForOpen<Error = <A as LeaseForSeal>::Error>,
{
    type Error = LeasedSessionFactCodecError<<A as LeaseForSeal>::Error>;

    async fn seal(
        &self,
        key: &SessionKey,
        event_id: EventId,
        event_type: &str,
        original_plaintext: &[u8],
    ) -> Result<Vec<u8>, Self::Error> {
        if original_plaintext.len() > MAX_SESSION_FACT_PLAINTEXT_BYTES {
            return Err(LeasedSessionFactCodecError::TooLarge);
        }
        let context = self.sealing_context(key, event_id, event_type)?;
        let envelope = LeasedSealer::new(self.authority.clone())
            .seal_envelope(&context, original_plaintext)
            .await
            .map_err(map_seal_error)?;
        Self::validate_wraps(envelope.wraps()).map_err(|_| LeasedSessionFactCodecError::InvalidLease)?;
        let encoded = envelope.encode();
        if encoded.len() > MAX_SEALED_SESSION_FACT_BYTES {
            return Err(LeasedSessionFactCodecError::TooLarge);
        }
        Ok(encoded)
    }

    async fn open(
        &self,
        key: &SessionKey,
        event_id: EventId,
        event_type: &str,
        envelope: &[u8],
    ) -> Result<Vec<u8>, Self::Error> {
        if envelope.len() > MAX_SEALED_SESSION_FACT_BYTES {
            return Err(LeasedSessionFactCodecError::TooLarge);
        }
        if envelope.is_empty() {
            return Err(LeasedSessionFactCodecError::MalformedEnvelope);
        }
        let context = self.sealing_context(key, event_id, event_type)?;
        let envelope = SealedEnvelope::decode(envelope).map_err(map_decode_error)?;
        if envelope.series_id() != &context.series_id() {
            return Err(LeasedSessionFactCodecError::ContextMismatch);
        }
        Self::validate_wraps(envelope.wraps())?;
        let plaintext = LeasedOpener::new(self.authority.clone())
            .open_envelope(&envelope, &context)
            .await
            .map_err(map_open_error)?;
        if plaintext.len() > MAX_SESSION_FACT_PLAINTEXT_BYTES {
            return Err(LeasedSessionFactCodecError::TooLarge);
        }
        Ok(plaintext.to_vec())
    }
}

fn map_seal_error<E>(error: LeasedSealError<E>) -> LeasedSessionFactCodecError<E>
where
    E: Error + Send + Sync + 'static,
{
    match error {
        LeasedSealError::Lease(error) => LeasedSessionFactCodecError::Authority(error),
        LeasedSealError::LeaseScope => LeasedSessionFactCodecError::InvalidLease,
        LeasedSealError::Units(_) => LeasedSessionFactCodecError::TooLarge,
        LeasedSealError::Seal(error) => map_inner_seal_error(error),
    }
}

fn map_inner_seal_error<E>(error: SealError) -> LeasedSessionFactCodecError<E>
where
    E: Error + Send + Sync + 'static,
{
    match error {
        SealError::TooLarge(_) => LeasedSessionFactCodecError::TooLarge,
        SealError::KeySeriesMismatch { .. } => LeasedSessionFactCodecError::InvalidLease,
        SealError::Aad(_) => LeasedSessionFactCodecError::InvalidContext,
        SealError::KeyRejected(_) | SealError::SealFailed(_) | SealError::Ciphertext(_) => {
            LeasedSessionFactCodecError::Authentication
        }
    }
}

fn map_open_error<E>(error: LeasedOpenError<E>) -> LeasedSessionFactCodecError<E>
where
    E: Error + Send + Sync + 'static,
{
    match error {
        LeasedOpenError::Lease(error) => LeasedSessionFactCodecError::Authority(error),
        LeasedOpenError::LeaseScope => LeasedSessionFactCodecError::ContextMismatch,
        LeasedOpenError::Envelope(error) => map_envelope_error(error),
        LeasedOpenError::Open(error) => map_inner_open_error(error),
    }
}

fn map_inner_open_error<E>(error: OpenError) -> LeasedSessionFactCodecError<E>
where
    E: Error + Send + Sync + 'static,
{
    match error {
        OpenError::Envelope(error) => map_envelope_error(error),
        OpenError::LayoutMismatch { .. }
        | OpenError::SeriesMismatch { .. }
        | OpenError::KeySeriesMismatch { .. }
        | OpenError::GenerationMismatch { .. } => LeasedSessionFactCodecError::ContextMismatch,
        OpenError::Aad(_) => LeasedSessionFactCodecError::InvalidContext,
        OpenError::KeyRejected(_) | OpenError::IntegrityFailure => LeasedSessionFactCodecError::Authentication,
    }
}

fn map_decode_error<E>(error: EnvelopeDecodeError) -> LeasedSessionFactCodecError<E>
where
    E: Error + Send + Sync + 'static,
{
    match error {
        EnvelopeDecodeError::Wire(_) => LeasedSessionFactCodecError::MalformedEnvelope,
        EnvelopeDecodeError::Invalid(error) => map_envelope_error(error),
    }
}

fn map_envelope_error<E>(error: EnvelopeError) -> LeasedSessionFactCodecError<E>
where
    E: Error + Send + Sync + 'static,
{
    match error {
        EnvelopeError::Algorithm(_) | EnvelopeError::Layout(_) => LeasedSessionFactCodecError::UnsupportedFormat,
        EnvelopeError::Wraps(source) => match source {
            trogon_sealing::ShareWrapsError::Wrap {
                source: trogon_sealing::ShareWrapError::WrappingAlgorithm(_),
                ..
            } => LeasedSessionFactCodecError::UnsupportedFormat,
            _ => LeasedSessionFactCodecError::MalformedEnvelope,
        },
        EnvelopeError::MissingKeyRef
        | EnvelopeError::MissingSeriesId
        | EnvelopeError::SeriesId(_)
        | EnvelopeError::Generation(_)
        | EnvelopeError::Nonce(_)
        | EnvelopeError::Ciphertext(_)
        | EnvelopeError::MissingAadDescriptor => LeasedSessionFactCodecError::MalformedEnvelope,
    }
}
