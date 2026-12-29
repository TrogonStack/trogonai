//! Oldest retained Session sealing generation from stored sealed facts.
//!
//! ADR 0083 Decision 4 reconciles against the oldest live wrap. The generation
//! registry keeps only the current entry, so the owner reads retained sealed
//! fact envelopes. This reader never opens plaintext and never returns a data
//! key: only the envelope's [`DataKeyRef`] and ordered wraps.
//!
//! Delayed appends may store a lower generation after a higher one, so the
//! reader takes the lowest generation across a bounded contiguous snapshot
//! rather than the first matching envelope.
//!
//! Authority is the explicitly supplied sealing [`SeriesId`]. The physical
//! [`SessionStreamProfile`] authenticates the JetStream stream; its namespace
//! is never treated as the tenant. Multiple Session tenants may share one
//! stream (ADR 0083 Decision 4): structurally valid foreign Session envelopes
//! are skipped, while unexpected stores or layouts fail closed.

use std::num::{NonZeroU64, NonZeroUsize};
use std::time::Duration;

use async_nats::jetstream;
use nkeys::{KeyPair, KeyPairType};
use trogon_nats::{
    NatsToken,
    jetstream::{NativeStreamReadError, StrictNativeStreamReader},
};
use trogon_sealing::{
    AadLayout, DataKeyRef, EnvelopeDecodeError, Generation, SealedEnvelope, SeriesId, ShareWraps, StoreName, TenantId,
};

use crate::native::{SessionNativeError, SessionStreamProfile};

use super::{MAX_SEALED_SESSION_FACT_BYTES, SessionSealingConfigError};

/// How many leading stream messages may be inspected before the scan fails closed.
pub const DEFAULT_MAX_PREFIX_SCAN: NonZeroU64 = NonZeroU64::new(65_536).expect("non-zero");

const SESSION_EVENTS: &str = "SESSION_EVENTS";
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// One retained Session generation and the wraps stored with it.
#[derive(Clone, PartialEq, Eq)]
pub struct OldestRetainedSessionGeneration {
    key_ref: DataKeyRef,
    wraps: ShareWraps,
}

impl OldestRetainedSessionGeneration {
    pub fn key_ref(&self) -> &DataKeyRef {
        &self.key_ref
    }

    pub fn wraps(&self) -> &ShareWraps {
        &self.wraps
    }

    pub fn generation(&self) -> Generation {
        self.key_ref.generation()
    }
}

impl std::fmt::Debug for OldestRetainedSessionGeneration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OldestRetainedSessionGeneration")
            .field("key_ref", &self.key_ref)
            .field("wraps", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum OldestRetainedSessionGenerationError {
    #[error("Session sealing series is not an authorized SESSION_EVENTS series")]
    Series,
    #[error("Session stream profile does not match the authorized sealing series")]
    ProfileSeriesMismatch,
    #[error(transparent)]
    Profile(#[from] SessionNativeError),
    #[error("Session sealing configuration is invalid")]
    Config(SessionSealingConfigError),
    #[error("the Session event stream incarnation changed")]
    StreamChanged,
    #[error("retained Session history is incomplete or has lost its prefix")]
    IncompleteHistory,
    #[error("a retained Session fact envelope is malformed or unsupported")]
    MalformedEnvelope,
    #[error("retained Session wraps conflict for the selected generation")]
    ConflictingWraps,
    #[error("a retained Session fact exceeds the sealed size bound")]
    TooLarge,
    #[error("cannot inspect the current Session stream")]
    Inspect(#[source] jetstream::stream::InfoError),
    #[error("cannot open the protected Session stream")]
    OpenStream(#[source] jetstream::context::GetStreamError),
    #[error("cannot read a retained Session fact")]
    Read(#[source] NativeStreamReadError),
}

/// Owner-side reader of the oldest retained Session sealing generation.
///
/// Constructed only with an explicit sealing [`SeriesId`] and a
/// [`SessionStreamProfile`] for the physical stream. Callers must already
/// hold authority for that exact series; this type never invents a tenant
/// from the profile namespace or from unauthenticated metadata.
pub struct OldestRetainedSessionGenerationReader {
    series: SeriesId,
    profile: SessionStreamProfile,
    stream_token: NatsToken,
    /// Pinned stream incarnation from open. Compared as unix nanos so this
    /// crate does not need a direct `time` dependency.
    created_unix_nanos: i128,
    stream: jetstream::stream::Stream,
    reader: StrictNativeStreamReader,
    max_prefix_scan: NonZeroU64,
}

impl OldestRetainedSessionGenerationReader {
    /// Opens an existing protected Session stream for the authorized series.
    pub async fn open(
        js: jetstream::Context,
        profile: &SessionStreamProfile,
        series: SeriesId,
    ) -> Result<Self, OldestRetainedSessionGenerationError> {
        Self::open_with_limit(js, profile, series, DEFAULT_MAX_PREFIX_SCAN).await
    }

    /// Like [`Self::open`], with an explicit prefix scan bound.
    pub async fn open_with_limit(
        js: jetstream::Context,
        profile: &SessionStreamProfile,
        series: SeriesId,
        max_prefix_scan: NonZeroU64,
    ) -> Result<Self, OldestRetainedSessionGenerationError> {
        validate_series(&series)?;
        if profile.stream_name() != SESSION_EVENTS {
            return Err(OldestRetainedSessionGenerationError::ProfileSeriesMismatch);
        }
        let stream = js
            .get_stream(profile.stream_name())
            .await
            .map_err(OldestRetainedSessionGenerationError::OpenStream)?;
        let info = stream.cached_info();
        profile.validate(&info.config)?;
        let maximum = NonZeroUsize::new(MAX_SEALED_SESSION_FACT_BYTES).ok_or(
            OldestRetainedSessionGenerationError::Config(SessionSealingConfigError::InvalidStream),
        )?;
        let reader = StrictNativeStreamReader::new(js, maximum, READ_TIMEOUT)
            .map_err(OldestRetainedSessionGenerationError::Read)?;
        let stream_token = NatsToken::new(profile.stream_name())
            .map_err(|_| OldestRetainedSessionGenerationError::Config(SessionSealingConfigError::InvalidStream))?;
        Ok(Self {
            series,
            profile: profile.clone(),
            stream_token,
            created_unix_nanos: info.created.unix_timestamp_nanos(),
            stream,
            reader,
            max_prefix_scan,
        })
    }

    pub fn series(&self) -> &SeriesId {
        &self.series
    }

    /// Yields the oldest retained generation and wraps for the authorized series.
    ///
    /// `None` means the scanned stream holds no sealed fact for that series.
    /// The scan never decrypts envelopes or returns key material.
    pub async fn oldest_retained(
        &self,
    ) -> Result<Option<OldestRetainedSessionGeneration>, OldestRetainedSessionGenerationError> {
        let info = self.inspect_current().await?;
        if info.state.messages == 0 && info.state.last_sequence == 0 {
            return Ok(None);
        }
        // A raised first sequence means retained history lost its prefix.
        if info.state.first_sequence != 1
            || info.state.messages != info.state.last_sequence
            || info.state.messages > self.max_prefix_scan.get()
        {
            return Err(OldestRetainedSessionGenerationError::IncompleteHistory);
        }

        let last_seq = info.state.last_sequence;
        let mut sequence = NonZeroU64::MIN;
        let mut selected: Option<OldestRetainedSessionGeneration> = None;

        loop {
            let Some(message) = self
                .reader
                .read_sequence(&self.stream_token, sequence)
                .await
                .map_err(OldestRetainedSessionGenerationError::Read)?
            else {
                return Err(OldestRetainedSessionGenerationError::IncompleteHistory);
            };
            if message.payload.len() > MAX_SEALED_SESSION_FACT_BYTES {
                return Err(OldestRetainedSessionGenerationError::TooLarge);
            }
            match SealedEnvelope::decode(&message.payload) {
                Ok(envelope) => {
                    consider_envelope(&self.series, &envelope, &mut selected)?;
                }
                Err(EnvelopeDecodeError::Wire(_)) | Err(EnvelopeDecodeError::Invalid(_)) => {
                    // Sealing-required Session streams refuse unmarked or broken
                    // payloads rather than skipping them as foreign plaintext.
                    return Err(OldestRetainedSessionGenerationError::MalformedEnvelope);
                }
            }

            if sequence.get() >= last_seq {
                break;
            }
            sequence = sequence
                .checked_add(1)
                .ok_or(OldestRetainedSessionGenerationError::IncompleteHistory)?;
        }

        // Re-check incarnation and profile after the snapshot so a rebuild or
        // config drift during the scan cannot be mistaken for retained history.
        let _ = self.inspect_current().await?;
        Ok(selected)
    }

    async fn inspect_current(&self) -> Result<jetstream::stream::Info, OldestRetainedSessionGenerationError> {
        let info = self
            .stream
            .get_info()
            .await
            .map_err(OldestRetainedSessionGenerationError::Inspect)?;
        if info.created.unix_timestamp_nanos() != self.created_unix_nanos {
            return Err(OldestRetainedSessionGenerationError::StreamChanged);
        }
        self.profile.validate(&info.config)?;
        Ok(info)
    }
}

fn consider_envelope(
    authorized: &SeriesId,
    envelope: &SealedEnvelope,
    selected: &mut Option<OldestRetainedSessionGeneration>,
) -> Result<(), OldestRetainedSessionGenerationError> {
    if validate_series(envelope.series_id()).is_err() || envelope.layout() != AadLayout::StreamEvent {
        return Err(OldestRetainedSessionGenerationError::MalformedEnvelope);
    }
    if envelope.series_id() != authorized {
        // ADR 0083 Decision 4: multiple Session tenants may share one stream.
        return Ok(());
    }

    let generation = envelope.generation();
    match selected {
        Some(current) if current.generation() == generation => {
            if current.wraps() != envelope.wraps() {
                return Err(OldestRetainedSessionGenerationError::ConflictingWraps);
            }
        }
        Some(current) if current.generation().get() <= generation.get() => {}
        Some(_) | None => {
            *selected = Some(OldestRetainedSessionGeneration {
                key_ref: DataKeyRef::new(authorized.clone(), generation),
                wraps: envelope.wraps().clone(),
            });
        }
    }
    Ok(())
}

fn validate_series(series: &SeriesId) -> Result<(), OldestRetainedSessionGenerationError> {
    if !is_session_events_store(series.store()) {
        return Err(OldestRetainedSessionGenerationError::Series);
    }
    if !is_account_public_key(series.tenant()) {
        return Err(OldestRetainedSessionGenerationError::Series);
    }
    Ok(())
}

fn is_session_events_store(store: &StoreName) -> bool {
    matches!(store, StoreName::Stream(stream) if stream.as_str() == SESSION_EVENTS)
}

fn is_account_public_key(tenant: &TenantId) -> bool {
    KeyPair::from_public_key(tenant.as_str()).is_ok_and(|key| key.key_pair_type() == KeyPairType::Account)
}

#[cfg(test)]
mod tests;
