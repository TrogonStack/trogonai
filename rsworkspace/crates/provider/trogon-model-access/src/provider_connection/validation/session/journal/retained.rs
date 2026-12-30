//! Oldest retained Model Access journal sealing generation from stored envelopes.
//!
//! ADR 0083 Decision 4 reconciles against the oldest live wrap. The generation
//! registry keeps only the current entry, so an independent history reader scans
//! retained journal envelopes. This reader never opens plaintext and never
//! returns a data key: only the envelope's [`DataKeyRef`] and ordered wraps.
//!
//! Delayed appends may store a lower generation after a higher one, so the
//! reader takes the lowest generation across a bounded contiguous snapshot
//! rather than the first matching envelope.
//!
//! Authority is the explicitly supplied sealing [`SeriesId`] for one of the two
//! permanently protected journal stores. The existing journal profile check
//! authenticates the JetStream stream for that tenant; this type never creates
//! streams and never invents a tenant from unauthenticated metadata. Multiple
//! tenants may share one journal stream: structurally valid foreign journal
//! envelopes are skipped, while unexpected stores or layouts fail closed.
//!
//! Callers supply a least-privileged JetStream [`Context`] that can only INFO
//! and sequence-read the pinned journal stream.

use std::num::{NonZeroU64, NonZeroUsize};
#[cfg(any(test, feature = "session-monitor"))]
use trogon_key_custody::journal_generation::RetainedJournalHistory;

use async_nats::jetstream;
use trogon_nats::{
    NatsToken,
    jetstream::{NativeStreamReadError, StrictNativeStreamReader},
};
use trogon_sealing::{
    AadLayout, DataKeyRef, EnvelopeDecodeError, Generation, SealedEnvelope, SeriesId, ShareWraps, StoreName,
    StreamName, TenantId,
};
use trogon_secrets_client::TenantAccount;
use trogon_session_store::{MAX_SEALED_SESSION_FACT_BYTES, MAX_SESSION_FACT_PLAINTEXT_BYTES};

use super::super::constants::{COMPLETION_FILTER_SUFFIX, COMPLETION_KIND, PRIMARY_COMPLETIONS_STREAM};
use super::constants::{FILTER_SUFFIX, KIND, MAX_PLAINTEXT_BYTES, SENDER_RECOVERY_STREAM};
use super::shared::JournalProfile;

mod constants;

pub use constants::DEFAULT_MAX_PREFIX_SCAN;
use constants::READ_TIMEOUT;

/// One retained journal generation and the wraps stored with it.
#[derive(Clone, PartialEq, Eq)]
pub struct OldestRetainedJournalGeneration {
    key_ref: DataKeyRef,
    wraps: ShareWraps,
}

impl OldestRetainedJournalGeneration {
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

impl std::fmt::Debug for OldestRetainedJournalGeneration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OldestRetainedJournalGeneration")
            .field("key_ref", &self.key_ref)
            .field("wraps", &"<redacted>")
            .finish()
    }
}

/// Why a retained journal generation scan failed closed.
#[derive(Debug, thiserror::Error)]
pub enum OldestRetainedJournalGenerationError {
    #[error("journal sealing series is not an authorized provider journal series")]
    Series,
    #[error("the journal stream does not match the protected profile for this series")]
    Profile,
    #[error("the journal stream incarnation changed")]
    StreamChanged,
    #[error("retained journal history is incomplete or has lost its prefix")]
    IncompleteHistory,
    #[error("a retained journal envelope is malformed or unsupported")]
    MalformedEnvelope,
    #[error("retained journal wraps conflict for the selected generation")]
    ConflictingWraps,
    #[error("a retained journal envelope exceeds the sealed size bound")]
    TooLarge,
    #[error("cannot inspect the current journal stream")]
    Inspect(#[source] jetstream::stream::InfoError),
    #[error("cannot open the protected journal stream")]
    OpenStream(#[source] jetstream::context::GetStreamError),
    #[error("cannot read a retained journal envelope")]
    Read(#[source] NativeStreamReadError),
}

/// Owner-side reader of the oldest retained journal sealing generation.
///
/// Constructed only with an explicit sealing [`SeriesId`] for
/// `PROVIDER_PRIMARY_COMPLETIONS` or `PROVIDER_SENDER_RECOVERIES`. Callers must
/// already hold authority for that exact series and supply a JetStream context
/// limited to that stream; this type never invents a tenant or creates storage.
pub struct OldestRetainedJournalGenerationReader {
    series: SeriesId,
    tenant: TenantAccount,
    profile: JournalProfile,
    stream_token: NatsToken,
    /// Pinned stream incarnation from open. Compared as unix nanos so this
    /// module does not need a direct `time` dependency.
    created_unix_nanos: i128,
    stream: jetstream::stream::Stream,
    reader: StrictNativeStreamReader,
    max_prefix_scan: NonZeroU64,
}

impl OldestRetainedJournalGenerationReader {
    /// Opens an existing protected journal stream for the authorized series.
    ///
    /// `js` should come from a least-privileged NATS identity that can only
    /// inspect and sequence-read the pinned journal stream.
    pub async fn open(js: jetstream::Context, series: SeriesId) -> Result<Self, OldestRetainedJournalGenerationError> {
        Self::open_with_limit(js, series, DEFAULT_MAX_PREFIX_SCAN).await
    }

    /// Like [`Self::open`], with an explicit prefix scan bound.
    pub async fn open_with_limit(
        js: jetstream::Context,
        series: SeriesId,
        max_prefix_scan: NonZeroU64,
    ) -> Result<Self, OldestRetainedJournalGenerationError> {
        let (tenant, profile) = authorized_journal(&series)?;
        let stream = js
            .get_stream(profile.stream)
            .await
            .map_err(OldestRetainedJournalGenerationError::OpenStream)?;
        let info = stream.cached_info();
        profile
            .check(info, &tenant)
            .map_err(|_| OldestRetainedJournalGenerationError::Profile)?;
        let maximum =
            NonZeroUsize::new(MAX_SEALED_SESSION_FACT_BYTES).ok_or(OldestRetainedJournalGenerationError::Profile)?;
        let reader = StrictNativeStreamReader::new(js, maximum, READ_TIMEOUT)
            .map_err(OldestRetainedJournalGenerationError::Read)?;
        let stream_token = NatsToken::new(profile.stream).map_err(|_| OldestRetainedJournalGenerationError::Profile)?;
        Ok(Self {
            series,
            tenant,
            profile,
            stream_token,
            created_unix_nanos: info.created.unix_timestamp_nanos(),
            stream,
            reader,
            max_prefix_scan,
        })
    }

    /// Opens the primary completion journal for an authorized tenant account.
    pub async fn primary_completions(
        js: jetstream::Context,
        tenant: TenantAccount,
    ) -> Result<Self, OldestRetainedJournalGenerationError> {
        Self::open(js, journal_series(&tenant, PRIMARY_COMPLETIONS_STREAM)?).await
    }

    /// Opens the sender recovery journal for an authorized tenant account.
    pub async fn sender_recoveries(
        js: jetstream::Context,
        tenant: TenantAccount,
    ) -> Result<Self, OldestRetainedJournalGenerationError> {
        Self::open(js, journal_series(&tenant, SENDER_RECOVERY_STREAM)?).await
    }

    pub fn series(&self) -> &SeriesId {
        &self.series
    }

    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    pub fn stream_name(&self) -> &'static str {
        self.profile.stream
    }

    /// Yields the oldest retained generation and wraps for the authorized series.
    ///
    /// `None` means the scanned stream holds no sealed envelope for that series.
    /// The scan never decrypts envelopes or returns key material.
    pub async fn oldest_retained(
        &self,
    ) -> Result<Option<OldestRetainedJournalGeneration>, OldestRetainedJournalGenerationError> {
        let info = self.inspect_current().await?;
        if info.state.messages == 0 && info.state.last_sequence == 0 {
            return Ok(None);
        }
        // A raised first sequence means retained history lost its prefix.
        if info.state.first_sequence != 1
            || info.state.messages != info.state.last_sequence
            || info.state.messages > self.max_prefix_scan.get()
        {
            return Err(OldestRetainedJournalGenerationError::IncompleteHistory);
        }

        let last_seq = info.state.last_sequence;
        let mut sequence = NonZeroU64::MIN;
        let mut selected: Option<OldestRetainedJournalGeneration> = None;

        loop {
            let Some(message) = self
                .reader
                .read_sequence(&self.stream_token, sequence)
                .await
                .map_err(OldestRetainedJournalGenerationError::Read)?
            else {
                return Err(OldestRetainedJournalGenerationError::IncompleteHistory);
            };
            if message.payload.len() > MAX_SEALED_SESSION_FACT_BYTES {
                return Err(OldestRetainedJournalGenerationError::TooLarge);
            }
            match SealedEnvelope::decode(&message.payload) {
                Ok(envelope) => {
                    let tenant = message
                        .subject
                        .as_str()
                        .split('.')
                        .next()
                        .ok_or(OldestRetainedJournalGenerationError::MalformedEnvelope)?;
                    if envelope.series_id().store() != self.series.store()
                        || envelope.series_id().tenant().as_str() != tenant
                    {
                        return Err(OldestRetainedJournalGenerationError::MalformedEnvelope);
                    }
                    consider_envelope(&self.series, &envelope, &mut selected)?;
                }
                Err(EnvelopeDecodeError::Wire(_)) | Err(EnvelopeDecodeError::Invalid(_)) => {
                    // Permanently protected journals refuse unmarked or broken
                    // payloads rather than skipping them as foreign plaintext.
                    return Err(OldestRetainedJournalGenerationError::MalformedEnvelope);
                }
            }

            if sequence.get() >= last_seq {
                break;
            }
            sequence = sequence
                .checked_add(1)
                .ok_or(OldestRetainedJournalGenerationError::IncompleteHistory)?;
        }

        // Re-check incarnation and profile after the snapshot so a rebuild or
        // config drift during the scan cannot be mistaken for retained history.
        let _ = self.inspect_current().await?;
        Ok(selected)
    }

    async fn inspect_current(&self) -> Result<jetstream::stream::Info, OldestRetainedJournalGenerationError> {
        let info = self
            .stream
            .get_info()
            .await
            .map_err(OldestRetainedJournalGenerationError::Inspect)?;
        if info.created.unix_timestamp_nanos() != self.created_unix_nanos {
            return Err(OldestRetainedJournalGenerationError::StreamChanged);
        }
        self.profile
            .check(&info, &self.tenant)
            .map_err(|_| OldestRetainedJournalGenerationError::Profile)?;
        Ok(info)
    }
}

#[cfg(any(test, feature = "session-monitor"))]
impl RetainedJournalHistory for OldestRetainedJournalGenerationReader {
    type Error = OldestRetainedJournalGenerationError;

    fn series(&self) -> &SeriesId {
        &self.series
    }

    async fn oldest_retained(&self) -> Result<Option<(DataKeyRef, ShareWraps)>, Self::Error> {
        Ok(self
            .oldest_retained()
            .await?
            .map(|record| (record.key_ref, record.wraps)))
    }
}

/// Opens a least-privileged retained reader and returns the oldest generation.
///
/// Ergonomic one-shot for deployments that already hold an authorized
/// [`SeriesId`] and a JetStream context limited to that journal stream.
pub async fn oldest_retained_journal_generation(
    js: jetstream::Context,
    series: SeriesId,
) -> Result<Option<OldestRetainedJournalGeneration>, OldestRetainedJournalGenerationError> {
    OldestRetainedJournalGenerationReader::open(js, series)
        .await?
        .oldest_retained()
        .await
}

/// Series `<tenant>.PROVIDER_PRIMARY_COMPLETIONS` for an authorized account.
pub fn primary_completion_series(tenant: &TenantAccount) -> Result<SeriesId, OldestRetainedJournalGenerationError> {
    journal_series(tenant, PRIMARY_COMPLETIONS_STREAM)
}

/// Series `<tenant>.PROVIDER_SENDER_RECOVERIES` for an authorized account.
pub fn sender_recovery_series(tenant: &TenantAccount) -> Result<SeriesId, OldestRetainedJournalGenerationError> {
    journal_series(tenant, SENDER_RECOVERY_STREAM)
}

fn consider_envelope(
    authorized: &SeriesId,
    envelope: &SealedEnvelope,
    selected: &mut Option<OldestRetainedJournalGeneration>,
) -> Result<(), OldestRetainedJournalGenerationError> {
    if authorized_journal(envelope.series_id()).is_err() || envelope.layout() != AadLayout::StreamEvent {
        return Err(OldestRetainedJournalGenerationError::MalformedEnvelope);
    }
    if envelope.series_id() != authorized {
        // Multiple journal tenants may share one protected stream.
        return Ok(());
    }

    let generation = envelope.generation();
    match selected {
        Some(current) if current.generation() == generation => {
            if current.wraps() != envelope.wraps() {
                return Err(OldestRetainedJournalGenerationError::ConflictingWraps);
            }
        }
        Some(current) if current.generation().get() <= generation.get() => {}
        Some(_) | None => {
            *selected = Some(OldestRetainedJournalGeneration {
                key_ref: DataKeyRef::new(authorized.clone(), generation),
                wraps: envelope.wraps().clone(),
            });
        }
    }
    Ok(())
}

fn authorized_journal(
    series: &SeriesId,
) -> Result<(TenantAccount, JournalProfile), OldestRetainedJournalGenerationError> {
    let StoreName::Stream(stream) = series.store() else {
        return Err(OldestRetainedJournalGenerationError::Series);
    };
    let tenant =
        TenantAccount::parse(series.tenant().as_str()).map_err(|_| OldestRetainedJournalGenerationError::Series)?;
    let profile = match stream.as_str() {
        PRIMARY_COMPLETIONS_STREAM => JournalProfile {
            stream: PRIMARY_COMPLETIONS_STREAM,
            kind: COMPLETION_KIND,
            suffix: COMPLETION_FILTER_SUFFIX,
            max_plaintext: MAX_SESSION_FACT_PLAINTEXT_BYTES,
        },
        SENDER_RECOVERY_STREAM => JournalProfile {
            stream: SENDER_RECOVERY_STREAM,
            kind: KIND,
            suffix: FILTER_SUFFIX,
            max_plaintext: MAX_PLAINTEXT_BYTES,
        },
        _ => return Err(OldestRetainedJournalGenerationError::Series),
    };
    Ok((tenant, profile))
}

fn journal_series(
    tenant: &TenantAccount,
    stream: &'static str,
) -> Result<SeriesId, OldestRetainedJournalGenerationError> {
    let tenant = TenantId::new(tenant.as_str()).map_err(|_| OldestRetainedJournalGenerationError::Series)?;
    let store = StreamName::new(stream).map_err(|_| OldestRetainedJournalGenerationError::Series)?;
    Ok(SeriesId::new(tenant, StoreName::from(store)))
}

#[cfg(test)]
mod tests;
