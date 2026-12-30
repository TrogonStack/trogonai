//! Explicit operator initialization of the first Journal sealing generation.
//!
//! Ordinary lease issuance and broker `prepare` never create generation 1.
//! This path requires independent operator TLS JetStream access for the durable
//! registry and invalidation publisher, the broker Key Custody data plane, an
//! independent Journal history reader identity (not the operator connection), an
//! explicit authenticated tenant, series-bound first-creation confirmation, a
//! live restore-fence attestation that is re-checked after the create, and
//! [`JournalGenerationRegistry::initialize`].

use std::sync::Arc;

use async_nats::jetstream;
use trogon_key_custody::journal_generation::{
    JournalGenerationCustody, JournalGenerationError, JournalGenerationRegistry, JournalStore,
};
use trogon_sealing::{SealingUnits, SeriesId};
use trogon_session_store::{OldestRetainedJournalGenerationError, OldestRetainedJournalGenerationReader};
use trogon_std::ReadFile;

use super::journal_issuer_custody::{require_authorized_journal_tenant, trusted_journal_series};
use crate::TenantAccount;
use crate::broker::store::{RestoreFence, RestoreFenceError};
use crate::journal_invalidation_publisher::{JournalInvalidationPublishError, JournalInvalidationPublisher};

use super::{BrokerStartupError, NativeConnectorStartup};

/// Why the operator could not create the first Journal generation.
#[derive(Debug, thiserror::Error)]
pub enum JournalSeriesOperatorError {
    #[error(
        "Journal series initialization requires confirming the exact {{tenant}}.PROVIDER_PRIMARY_COMPLETIONS or {{tenant}}.PROVIDER_SENDER_RECOVERIES series"
    )]
    Confirmation,
    #[error("could not bind the Journal invalidation publisher")]
    Invalidation(#[source] JournalInvalidationPublishError),
    #[error("could not access the durable SEALING_DATA_KEYS registry")]
    Registry(#[source] JournalGenerationError),
    #[error("the independently governed restore fence refused attestation")]
    RestoreFence(#[source] RestoreFenceError),
    #[error("the restore fence moved before Journal series creation")]
    RestoreFenceMoved,
    /// Generation 1 may already exist. Inspect registry and retained history;
    /// do not retry automatically. Carries no source to avoid leaking internals.
    #[error(
        "Journal series creation is uncertain. Inspect the registry and retained history and do not retry automatically"
    )]
    PostCreateVerification,
    #[error("could not inspect retained Journal history under the configured reader identity")]
    History(#[source] OldestRetainedJournalGenerationError),
    #[error("the independent Journal history reader does not match the authorized series")]
    HistoryMismatch,
    /// Retained sealed history, incomplete history, a tombstone, or a stream
    /// incarnation change prevents first creation.
    #[error("Journal series initialization refused an unsafe restore or resurrection")]
    UnsafeRestore(#[source] UnsafeJournalSeriesRestore),
    #[error("the Journal series is already initialized")]
    AlreadyInitialized,
    #[error(transparent)]
    Broker(#[from] BrokerStartupError),
}

/// Fail-closed restore/resurrection outcomes distinct from a clean first series.
#[derive(Debug, thiserror::Error)]
pub enum UnsafeJournalSeriesRestoreError {
    #[error("the Journal series registry entry is a tombstone and cannot be resurrected")]
    Tombstone,
    #[error("the Journal stream already retains sealed facts for this series")]
    RetainedHistory,
    #[error(transparent)]
    History(OldestRetainedJournalGenerationError),
}

pub use UnsafeJournalSeriesRestoreError as UnsafeJournalSeriesRestore;

impl NativeConnectorStartup {
    /// Creates generation 1 for one explicit tenant and journal store after independent proofs.
    ///
    /// Authorities that must already exist and agree:
    /// - `confirm_first_creation` exactly equal to `{tenant}.{store}`
    /// - this startup's restore fence (attested before and after the create)
    /// - independent `history_js` reader for the authorized series (never the
    ///   operator JetStream connection)
    /// - broker Key Custody NATS plus data-plane OpenBao tokens
    /// - operator JetStream with `SEALING_DATA_KEYS` and `SEALING_KEY_INVALIDATIONS`
    /// - pre-existing protected journal stream for `store`
    ///
    /// Never invents the tenant. Never creates streams or the restore fence.
    /// Never scans history on the operator connection. Distinguishes unsafe
    /// restore/resurrection from a clean first series. No runtime fallback.
    pub async fn initialize_new_journal_series(
        &self,
        tenant: &TenantAccount,
        store: JournalStore,
        confirm_first_creation: &SeriesId,
        operator_js: jetstream::Context,
        history_js: jetstream::Context,
        fs: Arc<dyn ReadFile + Send + Sync>,
    ) -> Result<(), JournalSeriesOperatorError> {
        require_authorized_journal_tenant(&self.tenants, tenant)?;
        let series = trusted_series(tenant, store)?;
        if confirm_first_creation != &series {
            return Err(JournalSeriesOperatorError::Confirmation);
        }

        let publisher = JournalInvalidationPublisher::bind(operator_js.clone(), store)
            .await
            .map_err(JournalSeriesOperatorError::Invalidation)?;
        let custody = self
            .open_configured_journal_generation_custody(tenant, store, fs, publisher)
            .await?;

        // History proof uses the independent Journal history reader identity,
        // never the operator JetStream connection.
        let reader = OldestRetainedJournalGenerationReader::open(history_js, series.clone())
            .await
            .map_err(JournalSeriesOperatorError::History)?;
        if reader.series() != &series || reader.stream_name() != store.as_str() {
            return Err(JournalSeriesOperatorError::HistoryMismatch);
        }

        let registry = JournalGenerationRegistry::bind(operator_js, store)
            .await
            .map_err(JournalSeriesOperatorError::Registry)?;

        initialize_first_generation(&self.restore_fence, &registry, &series, &custody, &reader).await
    }
}

/// Shared production create: attest the restore fence, prove absent retained
/// history and an uninitialized registry, initialize generation 1 through the
/// custody trait, then recheck the fence and history. Post-create mismatches
/// become [`JournalSeriesOperatorError::PostCreateVerification`].
async fn initialize_first_generation(
    fence: &RestoreFence,
    registry: &JournalGenerationRegistry,
    series: &SeriesId,
    custody: &impl JournalGenerationCustody,
    reader: &OldestRetainedJournalGenerationReader,
) -> Result<(), JournalSeriesOperatorError> {
    if reader.series() != series {
        return Err(JournalSeriesOperatorError::HistoryMismatch);
    }
    let fence_before = fence
        .current()
        .await
        .map_err(JournalSeriesOperatorError::RestoreFence)?;
    require_absent_retained(reader).await?;
    require_uninitialized_registry(registry, series).await?;
    if fence
        .current()
        .await
        .map_err(JournalSeriesOperatorError::RestoreFence)?
        != fence_before
    {
        return Err(JournalSeriesOperatorError::RestoreFenceMoved);
    }
    registry
        .initialize(series, custody)
        .await
        .map_err(map_initialize_error)?;
    verify_after_create(fence, fence_before, registry, reader).await
}

async fn verify_after_create(
    fence: &RestoreFence,
    fence_before: u64,
    registry: &JournalGenerationRegistry,
    reader: &OldestRetainedJournalGenerationReader,
) -> Result<(), JournalSeriesOperatorError> {
    require_absent_retained(reader)
        .await
        .map_err(|_| JournalSeriesOperatorError::PostCreateVerification)?;
    let current = registry
        .current(reader.series())
        .await
        .map_err(|_| JournalSeriesOperatorError::PostCreateVerification)?;
    if current.key_ref().generation().get() != 1 || current.reserved() != SealingUnits::ZERO {
        return Err(JournalSeriesOperatorError::PostCreateVerification);
    }
    let Ok(fence_after) = fence.current().await else {
        return Err(JournalSeriesOperatorError::PostCreateVerification);
    };
    if fence_before != fence_after {
        return Err(JournalSeriesOperatorError::PostCreateVerification);
    }
    Ok(())
}

fn trusted_series(tenant: &TenantAccount, store: JournalStore) -> Result<SeriesId, JournalSeriesOperatorError> {
    Ok(trusted_journal_series(tenant, store)?.1)
}

async fn require_absent_retained(
    reader: &OldestRetainedJournalGenerationReader,
) -> Result<(), JournalSeriesOperatorError> {
    match reader.oldest_retained().await {
        Ok(None) => Ok(()),
        Ok(Some(_)) => Err(JournalSeriesOperatorError::UnsafeRestore(
            UnsafeJournalSeriesRestore::RetainedHistory,
        )),
        Err(error) if is_unsafe_history(&error) => Err(JournalSeriesOperatorError::UnsafeRestore(
            UnsafeJournalSeriesRestore::History(error),
        )),
        Err(error) => Err(JournalSeriesOperatorError::History(error)),
    }
}

async fn require_uninitialized_registry(
    registry: &JournalGenerationRegistry,
    series: &SeriesId,
) -> Result<(), JournalSeriesOperatorError> {
    match registry.current(series).await {
        Err(JournalGenerationError::Missing) => Ok(()),
        Err(JournalGenerationError::Tombstone) => Err(JournalSeriesOperatorError::UnsafeRestore(
            UnsafeJournalSeriesRestore::Tombstone,
        )),
        Err(JournalGenerationError::AlreadyInitialized) => Err(JournalSeriesOperatorError::AlreadyInitialized),
        Err(error) => Err(JournalSeriesOperatorError::Registry(error)),
        Ok(_) => Err(JournalSeriesOperatorError::AlreadyInitialized),
    }
}

fn map_initialize_error(error: JournalGenerationError) -> JournalSeriesOperatorError {
    match error {
        JournalGenerationError::AlreadyInitialized => JournalSeriesOperatorError::AlreadyInitialized,
        JournalGenerationError::Tombstone => {
            JournalSeriesOperatorError::UnsafeRestore(UnsafeJournalSeriesRestore::Tombstone)
        }
        JournalGenerationError::Write(_) => JournalSeriesOperatorError::PostCreateVerification,
        JournalGenerationError::Series => JournalSeriesOperatorError::Confirmation,
        other => JournalSeriesOperatorError::Registry(other),
    }
}

fn is_unsafe_history(error: &OldestRetainedJournalGenerationError) -> bool {
    matches!(
        error,
        OldestRetainedJournalGenerationError::IncompleteHistory
            | OldestRetainedJournalGenerationError::MalformedEnvelope
            | OldestRetainedJournalGenerationError::StreamChanged
            | OldestRetainedJournalGenerationError::ConflictingWraps
            | OldestRetainedJournalGenerationError::TooLarge
    )
}

#[cfg(test)]
mod init_proof_tests;
#[cfg(test)]
mod tests;
