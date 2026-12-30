//! ADR 0083 sealed-content authentication for stored Session facts.
//!
//! [`SealedSessionFactCodec`] uses the Session-specific sealing authority.
//! [`LeasedSessionFactCodec`] uses shared seal and open leases. Both bind the
//! same tenant, stream, subject, event ID and type to the stored envelope.
//! The deployment supplies the authority for the exact Session series.

use std::error::Error;
use std::future::Future;
use std::num::NonZeroU32;

use nkeys::{KeyPair, KeyPairType};
use trogon_decider_runtime::EventId;
use zeroize::Zeroizing;

use crate::{SessionFactCodec, SessionKey};

mod envelope;
mod journal_retained;
mod key_management;
mod leased;
mod retained;

#[cfg(test)]
mod tests;

pub use journal_retained::{
    OldestRetainedJournalGeneration, OldestRetainedJournalGenerationError, OldestRetainedJournalGenerationReader,
    PROVIDER_PRIMARY_COMPLETION_FILTER_SUFFIX, PROVIDER_PRIMARY_COMPLETIONS_STREAM, PROVIDER_SENDER_RECOVERIES_STREAM,
    PROVIDER_SENDER_RECOVERY_FILTER_SUFFIX,
};
pub use key_management::{KeyManagementSealing, KeyManagementSealingError, SessionSealingKeySource};
pub use leased::{LeasedSessionFactCodec, LeasedSessionFactCodecError};
pub use retained::{
    DEFAULT_MAX_PREFIX_SCAN, OldestRetainedSessionGeneration, OldestRetainedSessionGenerationError,
    OldestRetainedSessionGenerationReader,
};

mod constants;

use constants::{MAX_CONTEXT_TEXT_BYTES, MAX_WRAPPED_DEK_BYTES, MAX_WRAPPING_KEYS};
pub use constants::{MAX_SEALED_SESSION_FACT_BYTES, MAX_SESSION_FACT_PLAINTEXT_BYTES};

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SessionSealingConfigError {
    #[error("Session sealing tenant is not a NATS account public key")]
    InvalidTenant,
    #[error("Session sealing stream name is invalid")]
    InvalidStream,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SessionSealingValueError {
    #[error("Session sealing series is invalid")]
    InvalidSeries,
    #[error("Session sealing generation is invalid")]
    InvalidGeneration,
    #[error("Session sealing key reference is invalid")]
    InvalidKeyReference,
    #[error("Session sealing wrap is invalid")]
    InvalidWrap,
    #[error("Session sealing key set is invalid")]
    InvalidKeySet,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionFactContext {
    tenant: String,
    stream_name: String,
    key: SessionKey,
    event_id: EventId,
    event_type: String,
}

impl SessionFactContext {
    fn new(tenant: &str, stream_name: &str, key: &SessionKey, event_id: EventId, event_type: &str) -> Option<Self> {
        if event_type.is_empty() || event_type.len() > MAX_CONTEXT_TEXT_BYTES {
            return None;
        }
        Some(Self {
            tenant: tenant.to_owned(),
            stream_name: stream_name.to_owned(),
            key: key.clone(),
            event_id,
            event_type: event_type.to_owned(),
        })
    }

    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    pub fn stream_name(&self) -> &str {
        &self.stream_name
    }

    pub fn session_key(&self) -> &SessionKey {
        &self.key
    }

    pub fn event_id(&self) -> EventId {
        self.event_id
    }

    pub fn event_type(&self) -> &str {
        &self.event_type
    }

    pub fn stored_subject(&self) -> String {
        self.key.subject()
    }

    pub fn series(&self) -> String {
        format!("{}.{}", self.tenant, self.stream_name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDataKeyRef {
    series: String,
    generation: NonZeroU32,
}

impl SessionDataKeyRef {
    pub fn new(series: impl Into<String>, generation: NonZeroU32) -> Result<Self, SessionSealingValueError> {
        let series = series.into();
        if series.is_empty() || series.len() > 256 || series.bytes().any(|byte| byte.is_ascii_control() || byte == b' ')
        {
            return Err(SessionSealingValueError::InvalidSeries);
        }
        Ok(Self { series, generation })
    }

    pub fn series(&self) -> &str {
        &self.series
    }

    pub fn generation(&self) -> NonZeroU32 {
        self.generation
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct SessionKeyWrap {
    kek_ref: String,
    wrapped_dek: Vec<u8>,
}

impl SessionKeyWrap {
    pub fn new(kek_ref: impl Into<String>, wrapped_dek: Vec<u8>) -> Result<Self, SessionSealingValueError> {
        let kek_ref = kek_ref.into();
        if kek_ref.is_empty()
            || kek_ref.len() > 256
            || wrapped_dek.is_empty()
            || wrapped_dek.len() > MAX_WRAPPED_DEK_BYTES
        {
            return Err(SessionSealingValueError::InvalidWrap);
        }
        Ok(Self { kek_ref, wrapped_dek })
    }

    pub fn kek_ref(&self) -> &str {
        &self.kek_ref
    }

    pub fn wrapped_dek(&self) -> &[u8] {
        &self.wrapped_dek
    }
}

impl std::fmt::Debug for SessionKeyWrap {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SessionKeyWrap")
            .field("kek_ref", &self.kek_ref)
            .field("wrapped_dek_len", &self.wrapped_dek.len())
            .finish()
    }
}

pub struct SessionSealingLease {
    key_ref: SessionDataKeyRef,
    data_key: Zeroizing<[u8; 32]>,
    wraps: Vec<SessionKeyWrap>,
}

impl SessionSealingLease {
    pub fn new(
        key_ref: SessionDataKeyRef,
        data_key: Zeroizing<[u8; 32]>,
        wraps: Vec<SessionKeyWrap>,
    ) -> Result<Self, SessionSealingValueError> {
        if wraps.is_empty()
            || wraps.len() > MAX_WRAPPING_KEYS
            || wraps
                .iter()
                .enumerate()
                .any(|(index, wrap)| wraps[..index].iter().any(|prior| prior.kek_ref == wrap.kek_ref))
        {
            return Err(SessionSealingValueError::InvalidKeySet);
        }
        Ok(Self {
            key_ref,
            data_key,
            wraps,
        })
    }

    pub fn key_ref(&self) -> &SessionDataKeyRef {
        &self.key_ref
    }

    pub fn wraps(&self) -> &[SessionKeyWrap] {
        &self.wraps
    }

    fn data_key(&self) -> &[u8; 32] {
        &self.data_key
    }
}

impl std::fmt::Debug for SessionSealingLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SessionSealingLease")
            .field("key_ref", &self.key_ref)
            .field("data_key", &"[REDACTED]")
            .field("wraps", &self.wraps)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSealingKeySet {
    series: String,
    generation: NonZeroU32,
    wrapping_keys: Vec<trogon_key_management::KeyRef>,
}

impl SessionSealingKeySet {
    pub fn new(
        series: impl Into<String>,
        generation: NonZeroU32,
        wrapping_keys: Vec<trogon_key_management::KeyRef>,
    ) -> Result<Self, SessionSealingValueError> {
        let series = series.into();
        if series.is_empty()
            || series.len() > 256
            || wrapping_keys.is_empty()
            || wrapping_keys.len() > MAX_WRAPPING_KEYS
            || wrapping_keys
                .iter()
                .enumerate()
                .any(|(index, key)| wrapping_keys[..index].contains(key))
        {
            return Err(SessionSealingValueError::InvalidKeySet);
        }
        Ok(Self {
            series,
            generation,
            wrapping_keys,
        })
    }

    pub fn series(&self) -> &str {
        &self.series
    }

    pub fn generation(&self) -> NonZeroU32 {
        self.generation
    }

    pub fn wrapping_keys(&self) -> &[trogon_key_management::KeyRef] {
        &self.wrapping_keys
    }
}

/// Supplies the exact data-key lease for one Session fact operation.
///
/// Implementations own authoritative generation selection, custody wrapping
/// and any lease caching. The codec never substitutes a key when this
/// authority fails or returns material for a different context.
pub trait SessionSealingAuthority: Send + Sync {
    type Error: Error + Send + Sync + 'static;

    fn seal_lease(
        &self,
        context: &SessionFactContext,
    ) -> impl Future<Output = Result<SessionSealingLease, Self::Error>> + Send;

    fn open_lease(
        &self,
        context: &SessionFactContext,
        key_ref: &SessionDataKeyRef,
        wraps: &[SessionKeyWrap],
    ) -> impl Future<Output = Result<SessionSealingLease, Self::Error>> + Send;
}

impl<T> SessionSealingAuthority for std::sync::Arc<T>
where
    T: SessionSealingAuthority + ?Sized,
{
    type Error = T::Error;

    async fn seal_lease(&self, context: &SessionFactContext) -> Result<SessionSealingLease, Self::Error> {
        (**self).seal_lease(context).await
    }

    async fn open_lease(
        &self,
        context: &SessionFactContext,
        key_ref: &SessionDataKeyRef,
        wraps: &[SessionKeyWrap],
    ) -> Result<SessionSealingLease, Self::Error> {
        (**self).open_lease(context, key_ref, wraps).await
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SealedSessionFactCodecError<E>
where
    E: Error + Send + Sync + 'static,
{
    #[error("Session sealing authority is unavailable")]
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
    #[error("Session sealing authority returned an invalid lease")]
    InvalidLease,
    #[error("Session fact sealing context is invalid")]
    InvalidContext,
}

#[derive(Clone)]
pub struct SealedSessionFactCodec<A> {
    authority: A,
    tenant: String,
    stream_name: String,
}

impl<A> SealedSessionFactCodec<A> {
    pub fn new(
        authority: A,
        tenant: impl Into<String>,
        stream_name: impl Into<String>,
    ) -> Result<Self, SessionSealingConfigError> {
        let tenant = tenant.into();
        let stream_name = stream_name.into();
        if !is_account_public_key(&tenant) {
            return Err(SessionSealingConfigError::InvalidTenant);
        }
        if !is_stream_name(&stream_name) {
            return Err(SessionSealingConfigError::InvalidStream);
        }
        Ok(Self {
            authority,
            tenant,
            stream_name,
        })
    }

    pub fn authority(&self) -> &A {
        &self.authority
    }

    fn context(
        &self,
        key: &SessionKey,
        event_id: EventId,
        event_type: &str,
    ) -> Result<SessionFactContext, SealedSessionFactCodecError<A::Error>>
    where
        A: SessionSealingAuthority,
    {
        SessionFactContext::new(&self.tenant, &self.stream_name, key, event_id, event_type)
            .ok_or(SealedSessionFactCodecError::InvalidContext)
    }

    fn validate_seal_lease(
        &self,
        context: &SessionFactContext,
        lease: &SessionSealingLease,
    ) -> Result<(), SealedSessionFactCodecError<A::Error>>
    where
        A: SessionSealingAuthority,
    {
        if lease.key_ref.series() != context.series()
            || lease.wraps.is_empty()
            || lease.wraps.len() > MAX_WRAPPING_KEYS
            || lease
                .wraps
                .iter()
                .enumerate()
                .any(|(index, wrap)| lease.wraps[..index].iter().any(|prior| prior.kek_ref == wrap.kek_ref))
        {
            return Err(SealedSessionFactCodecError::InvalidLease);
        }
        Ok(())
    }
}

impl<A> SessionFactCodec for SealedSessionFactCodec<A>
where
    A: SessionSealingAuthority,
{
    type Error = SealedSessionFactCodecError<A::Error>;

    async fn seal(
        &self,
        key: &SessionKey,
        event_id: EventId,
        event_type: &str,
        original_plaintext: &[u8],
    ) -> Result<Vec<u8>, Self::Error> {
        if original_plaintext.len() > MAX_SESSION_FACT_PLAINTEXT_BYTES {
            return Err(SealedSessionFactCodecError::TooLarge);
        }
        let context = self.context(key, event_id, event_type)?;
        let lease = self
            .authority
            .seal_lease(&context)
            .await
            .map_err(SealedSessionFactCodecError::Authority)?;
        self.validate_seal_lease(&context, &lease)?;
        let encoded = envelope::seal(&lease, &context, original_plaintext)?;
        if encoded.len() > MAX_SEALED_SESSION_FACT_BYTES {
            return Err(SealedSessionFactCodecError::TooLarge);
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
            return Err(SealedSessionFactCodecError::TooLarge);
        }
        let context = self.context(key, event_id, event_type)?;
        let envelope = envelope::open_envelope(envelope)?;
        if envelope.key_ref().series() != context.series() {
            return Err(SealedSessionFactCodecError::ContextMismatch);
        }
        let lease = self
            .authority
            .open_lease(&context, envelope.key_ref(), envelope.wraps())
            .await
            .map_err(SealedSessionFactCodecError::Authority)?;
        if lease.key_ref() != envelope.key_ref() || lease.wraps() != envelope.wraps() {
            return Err(SealedSessionFactCodecError::ContextMismatch);
        }
        envelope::open(&lease, &context, envelope)
    }
}

fn is_account_public_key(value: &str) -> bool {
    KeyPair::from_public_key(value).is_ok_and(|key| key.key_pair_type() == KeyPairType::Account)
}

fn is_stream_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}
