//! Oldest retained provider-journal sealing generation from stored envelopes.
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
//! permanently protected journal stores. The journal profile check authenticates
//! the JetStream stream for that tenant; this type never creates streams and
//! never invents a tenant from unauthenticated metadata. Multiple tenants may
//! share one journal stream: structurally valid foreign journal envelopes are
//! skipped, while unexpected stores or layouts fail closed.
//!
//! Callers supply a least-privileged JetStream [`Context`] that can only INFO
//! and sequence-read the pinned journal stream.

use std::num::{NonZeroU64, NonZeroUsize};

use async_nats::jetstream;
use nkeys::{KeyPair, KeyPairType};
use trogon_decider_nats::require_protected_history;
use trogon_nats::{
    NatsToken,
    jetstream::{NativeStreamReadError, StrictNativeStreamReader},
};
use trogon_sealing::{
    AadLayout, DataKeyRef, EnvelopeDecodeError, Generation, SealedEnvelope, SeriesId, ShareWraps, StoreName,
};

use super::{DEFAULT_MAX_PREFIX_SCAN, MAX_SEALED_SESSION_FACT_BYTES};

mod constants;

use constants::READ_TIMEOUT;
pub use constants::{
    PROVIDER_PRIMARY_COMPLETION_FILTER_SUFFIX, PROVIDER_PRIMARY_COMPLETIONS_STREAM, PROVIDER_SENDER_RECOVERIES_STREAM,
    PROVIDER_SENDER_RECOVERY_FILTER_SUFFIX,
};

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

#[derive(Clone, Copy)]
struct JournalProfile {
    stream: &'static str,
    suffix: &'static str,
}

impl JournalProfile {
    fn check(&self, info: &jetstream::stream::Info, tenant: &str) -> Result<(), OldestRetainedJournalGenerationError> {
        let config = &info.config;
        let subjects_ok = config
            .subjects
            .iter()
            .any(|subject| subject == &format!("{tenant}{}", self.suffix))
            && config
                .subjects
                .iter()
                .all(|subject| subject.strip_suffix(self.suffix).is_some_and(is_account_public_key));
        if config.name != self.stream
            || !subjects_ok
            || config.mirror.is_some()
            || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
            || config.republish.is_some()
            || require_protected_history(config).is_err()
            || info.state.messages != info.state.last_sequence
        {
            return Err(OldestRetainedJournalGenerationError::Profile);
        }
        Ok(())
    }
}

/// Owner-side reader of the oldest retained journal sealing generation.
///
/// Constructed only with an explicit sealing [`SeriesId`] for
/// `PROVIDER_PRIMARY_COMPLETIONS` or `PROVIDER_SENDER_RECOVERIES`. Callers must
/// already hold authority for that exact series and supply a JetStream context
/// limited to that stream; this type never invents a tenant or creates storage.
pub struct OldestRetainedJournalGenerationReader {
    series: SeriesId,
    profile: JournalProfile,
    stream_token: NatsToken,
    /// Pinned stream incarnation from open. Compared as unix nanos so this
    /// crate does not need a direct `time` dependency.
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
        let profile = authorized_journal(&series)?;
        let stream = js
            .get_stream(profile.stream)
            .await
            .map_err(OldestRetainedJournalGenerationError::OpenStream)?;
        let info = stream.cached_info();
        profile.check(info, series.tenant().as_str())?;
        let maximum =
            NonZeroUsize::new(MAX_SEALED_SESSION_FACT_BYTES).ok_or(OldestRetainedJournalGenerationError::Profile)?;
        let reader = StrictNativeStreamReader::new(js, maximum, READ_TIMEOUT)
            .map_err(OldestRetainedJournalGenerationError::Read)?;
        let stream_token = NatsToken::new(profile.stream).map_err(|_| OldestRetainedJournalGenerationError::Profile)?;
        Ok(Self {
            series,
            profile,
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
        self.profile.check(&info, self.series.tenant().as_str())?;
        Ok(info)
    }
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

fn authorized_journal(series: &SeriesId) -> Result<JournalProfile, OldestRetainedJournalGenerationError> {
    let StoreName::Stream(stream) = series.store() else {
        return Err(OldestRetainedJournalGenerationError::Series);
    };
    if !is_account_public_key(series.tenant().as_str()) {
        return Err(OldestRetainedJournalGenerationError::Series);
    }
    let profile = match stream.as_str() {
        PROVIDER_PRIMARY_COMPLETIONS_STREAM => JournalProfile {
            stream: PROVIDER_PRIMARY_COMPLETIONS_STREAM,
            suffix: PROVIDER_PRIMARY_COMPLETION_FILTER_SUFFIX,
        },
        PROVIDER_SENDER_RECOVERIES_STREAM => JournalProfile {
            stream: PROVIDER_SENDER_RECOVERIES_STREAM,
            suffix: PROVIDER_SENDER_RECOVERY_FILTER_SUFFIX,
        },
        _ => return Err(OldestRetainedJournalGenerationError::Series),
    };
    Ok(profile)
}

fn is_account_public_key(value: &str) -> bool {
    KeyPair::from_public_key(value).is_ok_and(|key| key.key_pair_type() == KeyPairType::Account)
}
