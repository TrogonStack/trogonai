//! Production startup composition for the dedicated Session lease issuer.
//!
//! [`NativeSessionLeaseIssuer`] binds one validated opt-in policy, a dedicated
//! authenticated broker client, Session generation custody, the boot xkey, and
//! an owner-supplied backend reconciliation port. It follows the same startup
//! shape as [`crate::custody_startup::NativeCustody`]: open protected surfaces
//! first, wait for watch catch-up, flush before serving, fail closed on watch
//! or authority loss, and cancel siblings cleanly on shutdown.
//!
//! The protected generation registry must already be initialized. This
//! composition never provisions it. The issuer checks that the current
//! generation opens under the authorized keys before it installs grants.

use std::future::Future;
use std::sync::Arc;

use async_nats::Client;
use async_nats::jetstream;
use nkeys::XKey;
use tokio_util::sync::CancellationToken;
use trogon_key_custody::session_generation::{SessionGeneration, SessionGenerationError, SessionGenerationRegistry};
use trogon_key_custody::session_invalidation::{
    SessionInvalidationDenied, SessionInvalidationReady, SessionInvalidationReceiver, SessionInvalidationWatch,
    SessionInvalidationWatchError,
};
use trogon_key_management::{KeyAdmissionView, UnwrapDek, WrapDek};

use crate::AdmissionLimit;
use crate::broker_token_envelope::{
    CurrentTokenSetKey, KeyCustodyTokenSetKeySeries, TenantKeyTierSource, TokenSetKeyHistory,
};
use crate::session_generation_custody::{SessionGenerationCustody, SessionGenerationCustodyError};
use crate::session_lease_access::{SessionLeaseAccessError, SessionLeaseGrants};
use crate::session_lease_server::{SessionLeaseServer, SessionLeaseServerError};
use crate::session_lease_startup::SessionLeaseStartupPolicy;

#[cfg(feature = "connector-authority")]
mod backend;
#[cfg(test)]
mod tests;

#[cfg(feature = "connector-authority")]
pub use backend::{SessionLeaseBackend, SessionLeaseBackendError};

/// Owner-supplied check that the series' current registry entry still unwraps
/// against authoritative backends.
///
/// [`Self::reconcile`] returns retained readiness the issuer holds for the
/// serving lifetime. Publishing a change or dropping the last sender
/// withdraws the backend's approval and stops issuance.
pub trait SessionLeaseBackendReconciliation: Send + Sync {
    type Error: std::error::Error + Send + Sync + 'static;

    fn reconcile(
        &self,
        generation: &SessionGeneration,
    ) -> impl Future<Output = Result<tokio::sync::watch::Receiver<()>, Self::Error>> + Send;
}

/// Dedicated Session sealing-lease issuer for one tenant policy.
pub struct NativeSessionLeaseIssuer<K, M, R> {
    policy: SessionLeaseStartupPolicy,
    custody: SessionGenerationCustody<K, M>,
    key: XKey,
    reconciliation: R,
}

impl<C, H, T, V, M, R> NativeSessionLeaseIssuer<KeyCustodyTokenSetKeySeries<C, H, T, V>, M, R>
where
    C: CurrentTokenSetKey + 'static,
    H: TokenSetKeyHistory + 'static,
    T: TenantKeyTierSource + 'static,
    V: KeyAdmissionView + 'static,
    M: WrapDek + UnwrapDek<Error = <M as WrapDek>::Error> + Send + Sync + 'static,
    R: SessionLeaseBackendReconciliation + 'static,
{
    /// Binds the validated policy to matching custody and boot material.
    ///
    /// Refuses when the policy tenant and custody series disagree, or when the
    /// boot xkey cannot seal.
    pub fn new(
        policy: SessionLeaseStartupPolicy,
        custody: SessionGenerationCustody<KeyCustodyTokenSetKeySeries<C, H, T, V>, M>,
        key: XKey,
        reconciliation: R,
    ) -> Result<Self, NativeSessionLeaseIssuerError> {
        if policy.tenant().as_str() != custody.tenant().as_str()
            || policy.tenant().as_str() != custody.series().tenant().as_str()
        {
            return Err(NativeSessionLeaseIssuerError::Tenant);
        }
        key.seal(&[], &XKey::new())
            .map_err(|_| NativeSessionLeaseIssuerError::Key)?;
        Ok(Self {
            policy,
            custody,
            key,
            reconciliation,
        })
    }

    pub(crate) fn policy(&self) -> &SessionLeaseStartupPolicy {
        &self.policy
    }

    /// Opens the invalidation watch, reconciles the already-initialized
    /// registry, installs validated grants, and serves until `shutdown` or
    /// until the watch or lease route fails closed.
    ///
    /// `client` must be the dedicated authenticated broker connection for this
    /// issuer. Use a separate read-only monitor connection for invalidations.
    /// Cancellation during any startup await returns `Ok(())` without
    /// joining the lease queue.
    pub async fn serve(
        self,
        client: Client,
        monitor_client: Client,
        limit: AdmissionLimit,
        shutdown: CancellationToken,
    ) -> Result<(), NativeSessionLeaseIssuerError> {
        self.serve_with_ready(client, monitor_client, limit, shutdown, || {})
            .await
    }

    pub(crate) async fn serve_with_ready(
        self,
        client: Client,
        monitor_client: Client,
        limit: AdmissionLimit,
        shutdown: CancellationToken,
        ready: impl FnOnce(),
    ) -> Result<(), NativeSessionLeaseIssuerError> {
        let context = jetstream::new(client.clone());
        let watch = tokio::select! {
            biased;
            () = shutdown.cancelled() => return Ok(()),
            result = SessionInvalidationWatch::bind(jetstream::new(monitor_client), self.custody.series().clone()) =>
                result.map_err(NativeSessionLeaseIssuerError::InvalidationWatch)?,
        };
        let mut receiver = watch.subscribe();
        let serve = async {
            let pinned = wait_until_ready(&mut receiver).await?;
            let mut monitor = receiver.clone();
            let reconcile_and_serve = async {
                let grants = SessionLeaseGrants::from_watch(
                    self.policy.tenant().clone(),
                    self.policy.capacity(),
                    receiver.clone(),
                )
                .map_err(NativeSessionLeaseIssuerError::Grants)?;
                let registry = SessionGenerationRegistry::bind(context)
                    .await
                    .map_err(NativeSessionLeaseIssuerError::Registry)?;
                let series = self.custody.series();
                let current = registry
                    .current(series)
                    .await
                    .map_err(NativeSessionLeaseIssuerError::Registry)?;
                let mut backend = self
                    .reconciliation
                    .reconcile(&current)
                    .await
                    .map_err(NativeSessionLeaseIssuerError::reconciliation)?;
                let grants = Arc::new(grants.with_backend(backend.clone()));
                let run = async {
                    // Exercise the actual unwrap path. A successful readiness report from
                    // the backend alone cannot authorize a stale or inaccessible key.
                    drop(
                        self.custody
                            .lease_for_open(&registry, current.key_ref(), current.wraps())
                            .await
                            .map_err(NativeSessionLeaseIssuerError::Custody)?,
                    );
                    let confirmed = registry
                        .current(self.custody.series())
                        .await
                        .map_err(NativeSessionLeaseIssuerError::Registry)?;
                    if confirmed.key_ref() != current.key_ref()
                        || confirmed.wraps() != current.wraps()
                        || receiver.require_ready()? != pinned
                    {
                        return Err(NativeSessionLeaseIssuerError::AuthorityLost);
                    }
                    for scope in self.policy.scopes() {
                        grants
                            .install(scope.clone())
                            .map_err(NativeSessionLeaseIssuerError::Grants)?;
                    }
                    let server =
                        SessionLeaseServer::bind(client, self.custody, registry, grants.clone(), self.key, limit)
                            .await
                            .map_err(NativeSessionLeaseIssuerError::Server)?;
                    if receiver.require_ready()? != pinned {
                        return Err(NativeSessionLeaseIssuerError::AuthorityLost);
                    }
                    grants
                        .advertised_revision()
                        .map_err(NativeSessionLeaseIssuerError::Grants)?;
                    ready();
                    server
                        .run(shutdown.child_token())
                        .await
                        .map_err(NativeSessionLeaseIssuerError::Server)
                };
                tokio::select! {
                    biased;
                    _ = backend.changed() => Err(NativeSessionLeaseIssuerError::AuthorityLost),
                    result = run => result,
                }
            };
            tokio::select! {
                biased;
                () = async {
                    while !monitor.authority_changed(pinned.health_generation()) {
                        if monitor.changed().await.is_err() { break; }
                    }
                } => Err(NativeSessionLeaseIssuerError::AuthorityLost),
                result = reconcile_and_serve => result,
            }
        };
        // Keep the watch and server in this future so cancellation or any
        // startup failure also drops every outstanding subscription and call.
        tokio::select! {
            biased;
            () = shutdown.cancelled() => Ok(()),
            result = watch.run(shutdown.child_token()) => {
                result.map_err(NativeSessionLeaseIssuerError::InvalidationWatch)?;
                Err(NativeSessionLeaseIssuerError::AuthorityLost)
            }
            result = serve => result,
        }
    }
}

async fn wait_until_ready(
    receiver: &mut SessionInvalidationReceiver,
) -> Result<SessionInvalidationReady, NativeSessionLeaseIssuerError> {
    loop {
        match receiver.require_ready() {
            Ok(ready) => return Ok(ready),
            Err(SessionInvalidationDenied::NotReady) => {
                receiver.changed().await.map_err(NativeSessionLeaseIssuerError::from)?;
            }
            Err(error) => return Err(NativeSessionLeaseIssuerError::from(error)),
        }
    }
}

/// Why the dedicated Session lease issuer refused to start or stopped serving.
#[derive(Debug, thiserror::Error)]
pub enum NativeSessionLeaseIssuerError {
    #[error("Session lease policy, custody and series must belong to the same tenant")]
    Tenant,
    #[error("Session lease issuer needs its private curve key")]
    Key,
    #[error("Session invalidation watch could not start or stopped")]
    InvalidationWatch(#[source] SessionInvalidationWatchError),
    #[error("Session invalidation authority was lost")]
    AuthorityLost,
    #[error(transparent)]
    InvalidationDenied(#[from] SessionInvalidationDenied),
    #[error("Session generation registry could not be opened or is not initialized")]
    Registry(#[source] SessionGenerationError),
    #[error("Session generation custody refused the series")]
    Custody(#[source] SessionGenerationCustodyError),
    #[error("Session backend reconciliation refused the current generation")]
    Reconciliation(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("Session lease grants could not be installed under the live watch")]
    Grants(#[source] SessionLeaseAccessError),
    #[error("Session lease route could not start or stopped serving")]
    Server(#[source] SessionLeaseServerError),
}

impl NativeSessionLeaseIssuerError {
    fn reconciliation<E>(error: E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        Self::Reconciliation(Box::new(error))
    }
}
