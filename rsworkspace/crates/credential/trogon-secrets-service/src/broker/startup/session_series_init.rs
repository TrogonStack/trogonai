//! Explicit operator initialization of the first Session sealing generation.
//!
//! Ordinary lease issuance and broker `prepare` never create generation 1.
//! This path requires independent operator TLS JetStream access for the durable
//! registry and invalidation publisher, the broker Key Custody data plane, the
//! configured Session history reader identity (not the operator connection), an
//! explicit authenticated tenant (never the Session namespace), series-bound
//! first-creation confirmation, a live restore-fence attestation that is
//! re-checked after the create, and [`SessionGenerationRegistry::initialize`].

use std::sync::Arc;

use async_nats::jetstream;
use trogon_key_custody::session_generation::{
    SessionGenerationCustody, SessionGenerationError, SessionGenerationRegistry,
};
use trogon_nats::NatsToken;
use trogon_sealing::{SealingUnits, SeriesId};
use trogon_session_store::{OldestRetainedSessionGenerationError, OldestRetainedSessionGenerationReader};
use trogon_std::ReadFile;

use super::session_issuer_custody::{require_authorized_policy_tenant, trusted_session_series};
use crate::TenantAccount;
use crate::broker::store::{RestoreFence, RestoreFenceError};
use crate::session_invalidation_publisher::{SessionInvalidationPublishError, SessionInvalidationPublisher};
use crate::session_lease_access::SESSION_EVENTS_STORE;

use super::{BrokerStartupError, ConnectorAuthoritiesError, NativeConnectorStartup};

/// Why the operator could not create the first Session generation.
#[derive(Debug, thiserror::Error)]
pub enum SessionSeriesOperatorError {
    #[error("Session series initialization requires confirming the exact {{tenant}}.SESSION_EVENTS series")]
    Confirmation,
    #[error("Session series initialization requires the configured Session history reader")]
    MissingSessionHistory(#[source] ConnectorAuthoritiesError),
    #[error("the explicit tenant, namespace, and replicas must match the configured Session history reader")]
    HistoryMismatch,
    #[error("could not bind the Session invalidation publisher")]
    Invalidation(#[source] SessionInvalidationPublishError),
    #[error("could not access the durable SEALING_DATA_KEYS registry")]
    Registry(#[source] SessionGenerationError),
    #[error("the independently governed restore fence refused attestation")]
    RestoreFence(#[source] RestoreFenceError),
    #[error("the restore fence moved before Session series creation")]
    RestoreFenceMoved,
    /// Generation 1 may already exist. Inspect registry and retained history;
    /// do not retry automatically. Carries no source to avoid leaking internals.
    #[error(
        "Session series creation is uncertain. Inspect the registry and retained history and do not retry automatically"
    )]
    PostCreateVerification,
    #[error("could not inspect retained Session history under the configured reader identity")]
    History(#[source] OldestRetainedSessionGenerationError),
    /// Retained sealed history, incomplete history, a tombstone, or a stream
    /// incarnation change prevents first creation.
    #[error("Session series initialization refused an unsafe restore or resurrection")]
    UnsafeRestore(#[source] UnsafeSessionSeriesRestore),
    #[error("the Session series is already initialized")]
    AlreadyInitialized,
    #[error(transparent)]
    Broker(#[from] BrokerStartupError),
}

/// Fail-closed restore/resurrection outcomes distinct from a clean first series.
#[derive(Debug, thiserror::Error)]
pub enum UnsafeSessionSeriesRestoreError {
    #[error("the Session series registry entry is a tombstone and cannot be resurrected")]
    Tombstone,
    #[error("SESSION_EVENTS already retains sealed facts for this series")]
    RetainedHistory,
    #[error(transparent)]
    History(OldestRetainedSessionGenerationError),
}

pub use UnsafeSessionSeriesRestoreError as UnsafeSessionSeriesRestore;

impl NativeConnectorStartup {
    /// Creates generation 1 for one explicit tenant after independent proofs.
    ///
    /// Authorities that must already exist and agree:
    /// - `confirm_first_creation` exactly equal to `{tenant}.SESSION_EVENTS`
    /// - this startup's restore fence (attested before and after the create)
    /// - configured `ready_session_history` matching `tenant`, `session_namespace`,
    ///   and `minimum_replicas`, read through the Session history reader identity
    /// - broker Key Custody NATS plus data-plane OpenBao tokens
    /// - operator JetStream with `SEALING_DATA_KEYS` and `SEALING_KEY_INVALIDATIONS`
    ///
    /// Never infers the tenant from `session_namespace`. Never creates streams
    /// or the restore fence. Never scans history on the operator connection.
    /// Distinguishes unsafe restore/resurrection from a clean first series.
    pub async fn initialize_new_session_series(
        &self,
        tenant: &TenantAccount,
        session_namespace: &NatsToken,
        minimum_replicas: usize,
        confirm_first_creation: &SeriesId,
        operator_js: jetstream::Context,
        fs: Arc<dyn ReadFile + Send + Sync>,
    ) -> Result<(), SessionSeriesOperatorError> {
        require_authorized_policy_tenant(&self.tenants, tenant)?;
        let series = trusted_series(tenant)?;
        if confirm_first_creation != &series {
            return Err(SessionSeriesOperatorError::Confirmation);
        }

        let history = self
            .config
            .ready_session_history()
            .map_err(SessionSeriesOperatorError::MissingSessionHistory)?;
        if history.tenant != *tenant
            || history.namespace.as_str() != session_namespace.as_str()
            || history.stream_name() != SESSION_EVENTS_STORE
            || history.minimum_replicas() != minimum_replicas
        {
            return Err(SessionSeriesOperatorError::HistoryMismatch);
        }

        let publisher = SessionInvalidationPublisher::bind(operator_js.clone())
            .await
            .map_err(SessionSeriesOperatorError::Invalidation)?;
        let custody = self.open_generation_custody_for_tenant(tenant, fs, publisher).await?;

        // History proof uses the broker Session history reader identity from
        // ready_session_history, never the operator JetStream connection.
        let reader = self
            .retained_session_generations(&custody)
            .await
            .map_err(SessionSeriesOperatorError::Broker)?;
        let registry = SessionGenerationRegistry::bind(operator_js)
            .await
            .map_err(SessionSeriesOperatorError::Registry)?;

        initialize_first_generation(&self.restore_fence, &registry, &series, &custody, &reader).await
    }
}

/// Shared production create: attest the restore fence, prove absent retained
/// history and an uninitialized registry, initialize generation 1 through the
/// custody trait, then recheck the fence and history. Post-create mismatches
/// become [`SessionSeriesOperatorError::PostCreateVerification`].
async fn initialize_first_generation(
    fence: &RestoreFence,
    registry: &SessionGenerationRegistry,
    series: &SeriesId,
    custody: &impl SessionGenerationCustody,
    reader: &OldestRetainedSessionGenerationReader,
) -> Result<(), SessionSeriesOperatorError> {
    if reader.series() != series {
        return Err(SessionSeriesOperatorError::HistoryMismatch);
    }
    let fence_before = fence
        .current()
        .await
        .map_err(SessionSeriesOperatorError::RestoreFence)?;
    require_absent_retained(reader).await?;
    require_uninitialized_registry(registry, series).await?;
    if fence
        .current()
        .await
        .map_err(SessionSeriesOperatorError::RestoreFence)?
        != fence_before
    {
        return Err(SessionSeriesOperatorError::RestoreFenceMoved);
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
    registry: &SessionGenerationRegistry,
    reader: &OldestRetainedSessionGenerationReader,
) -> Result<(), SessionSeriesOperatorError> {
    require_absent_retained(reader)
        .await
        .map_err(|_| SessionSeriesOperatorError::PostCreateVerification)?;
    let current = registry
        .current(reader.series())
        .await
        .map_err(|_| SessionSeriesOperatorError::PostCreateVerification)?;
    if current.key_ref().generation().get() != 1 || current.reserved() != SealingUnits::ZERO {
        return Err(SessionSeriesOperatorError::PostCreateVerification);
    }
    let Ok(fence_after) = fence.current().await else {
        return Err(SessionSeriesOperatorError::PostCreateVerification);
    };
    if fence_before != fence_after {
        return Err(SessionSeriesOperatorError::PostCreateVerification);
    }
    Ok(())
}

fn trusted_series(tenant: &TenantAccount) -> Result<SeriesId, SessionSeriesOperatorError> {
    Ok(trusted_session_series(tenant)?.1)
}

async fn require_absent_retained(
    reader: &OldestRetainedSessionGenerationReader,
) -> Result<(), SessionSeriesOperatorError> {
    match reader.oldest_retained().await {
        Ok(None) => Ok(()),
        Ok(Some(_)) => Err(SessionSeriesOperatorError::UnsafeRestore(
            UnsafeSessionSeriesRestore::RetainedHistory,
        )),
        Err(error) if is_unsafe_history(&error) => Err(SessionSeriesOperatorError::UnsafeRestore(
            UnsafeSessionSeriesRestore::History(error),
        )),
        Err(error) => Err(SessionSeriesOperatorError::History(error)),
    }
}

async fn require_uninitialized_registry(
    registry: &SessionGenerationRegistry,
    series: &SeriesId,
) -> Result<(), SessionSeriesOperatorError> {
    match registry.current(series).await {
        Err(SessionGenerationError::Missing) => Ok(()),
        Err(SessionGenerationError::Tombstone) => Err(SessionSeriesOperatorError::UnsafeRestore(
            UnsafeSessionSeriesRestore::Tombstone,
        )),
        Err(SessionGenerationError::AlreadyInitialized) => Err(SessionSeriesOperatorError::AlreadyInitialized),
        Err(error) => Err(SessionSeriesOperatorError::Registry(error)),
        Ok(_) => Err(SessionSeriesOperatorError::AlreadyInitialized),
    }
}

fn map_initialize_error(error: SessionGenerationError) -> SessionSeriesOperatorError {
    match error {
        SessionGenerationError::AlreadyInitialized => SessionSeriesOperatorError::AlreadyInitialized,
        SessionGenerationError::Tombstone => {
            SessionSeriesOperatorError::UnsafeRestore(UnsafeSessionSeriesRestore::Tombstone)
        }
        SessionGenerationError::Write(_) => SessionSeriesOperatorError::PostCreateVerification,
        SessionGenerationError::Series => SessionSeriesOperatorError::Confirmation,
        other => SessionSeriesOperatorError::Registry(other),
    }
}

fn is_unsafe_history(error: &OldestRetainedSessionGenerationError) -> bool {
    matches!(
        error,
        OldestRetainedSessionGenerationError::IncompleteHistory
            | OldestRetainedSessionGenerationError::MalformedEnvelope
            | OldestRetainedSessionGenerationError::StreamChanged
            | OldestRetainedSessionGenerationError::ConflictingWraps
            | OldestRetainedSessionGenerationError::TooLarge
    )
}

#[cfg(test)]
mod init_proof_tests;
#[cfg(test)]
mod tests;
