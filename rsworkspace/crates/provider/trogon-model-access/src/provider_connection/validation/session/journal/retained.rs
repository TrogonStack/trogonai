//! Oldest retained Model Access journal sealing generation from stored envelopes.
//!
//! Thin typed wrapper around the shared protected-journal history reader in
//! [`trogon_session_store`]. Model Access keeps [`TenantAccount`] convenience
//! entry points and the optional [`RetainedJournalHistory`] adaptation; the
//! scanner itself lives once beside the Session retained reader.

#[cfg(any(test, feature = "session-monitor"))]
use trogon_key_custody::journal_generation::RetainedJournalHistory;

use async_nats::jetstream;
#[cfg(any(test, feature = "session-monitor"))]
use trogon_sealing::{DataKeyRef, ShareWraps};
use trogon_sealing::{SeriesId, StoreName, StreamName, TenantId};
use trogon_secrets_client::TenantAccount;
use trogon_session_store::OldestRetainedJournalGenerationReader as SharedReader;

use super::super::constants::PRIMARY_COMPLETIONS_STREAM;
use super::constants::SENDER_RECOVERY_STREAM;

mod constants;

pub use constants::DEFAULT_MAX_PREFIX_SCAN;
pub use trogon_session_store::{OldestRetainedJournalGeneration, OldestRetainedJournalGenerationError};

/// Owner-side reader of the oldest retained journal sealing generation.
///
/// Constructed only with an explicit sealing [`SeriesId`] for
/// `PROVIDER_PRIMARY_COMPLETIONS` or `PROVIDER_SENDER_RECOVERIES`. Callers must
/// already hold authority for that exact series and supply a JetStream context
/// limited to that stream; this type never invents a tenant or creates storage.
pub struct OldestRetainedJournalGenerationReader {
    inner: SharedReader,
    tenant: TenantAccount,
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
        max_prefix_scan: std::num::NonZeroU64,
    ) -> Result<Self, OldestRetainedJournalGenerationError> {
        let tenant =
            TenantAccount::parse(series.tenant().as_str()).map_err(|_| OldestRetainedJournalGenerationError::Series)?;
        let inner = SharedReader::open_with_limit(js, series, max_prefix_scan).await?;
        Ok(Self { inner, tenant })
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
        self.inner.series()
    }

    pub fn tenant(&self) -> &TenantAccount {
        &self.tenant
    }

    pub fn stream_name(&self) -> &'static str {
        self.inner.stream_name()
    }

    /// Yields the oldest retained generation and wraps for the authorized series.
    ///
    /// `None` means the scanned stream holds no sealed envelope for that series.
    /// The scan never decrypts envelopes or returns key material.
    pub async fn oldest_retained(
        &self,
    ) -> Result<Option<OldestRetainedJournalGeneration>, OldestRetainedJournalGenerationError> {
        self.inner.oldest_retained().await
    }
}

#[cfg(any(test, feature = "session-monitor"))]
impl RetainedJournalHistory for OldestRetainedJournalGenerationReader {
    type Error = OldestRetainedJournalGenerationError;

    fn series(&self) -> &SeriesId {
        self.inner.series()
    }

    async fn oldest_retained(&self) -> Result<Option<(DataKeyRef, ShareWraps)>, Self::Error> {
        Ok(self
            .inner
            .oldest_retained()
            .await?
            .map(|record| (record.key_ref().clone(), record.wraps().clone())))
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
