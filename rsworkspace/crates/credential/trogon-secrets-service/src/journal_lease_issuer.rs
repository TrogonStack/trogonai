//! Run one provisioned provider journal under independent backend and invalidation watches.
//!
//! [`NativeJournalLeaseIssuers`] is the production Secrets service entry point
//! that supervises both managed journal stores for one tenant.

mod constants;
mod inventory;
mod pair;
mod proof;
use constants::{PROOF_INTERVAL, PROOF_TIMEOUT};
pub use inventory::{JournalLeaseInventory, JournalLeaseInventoryError};
pub use pair::{JournalLeaseIssuerConnections, NativeJournalLeaseIssuers};
pub use trogon_key_custody::journal_generation::RetainedJournalHistory;

use crate::AdmissionLimit;
use crate::broker_token_envelope::{
    CurrentTokenSetKey, KeyCustodyTokenSetKeySeries, TenantKeyTierSource, TokenSetKeyHistory,
};
use crate::journal_generation_custody::{JournalGenerationCustody, JournalGenerationCustodyError};
use crate::journal_lease_access::{JournalLeaseAccessError, JournalLeaseGrants};
use crate::journal_lease_server::{JournalLeaseServer, JournalLeaseServerError};
use async_nats::{Client, jetstream};
use nkeys::XKey;
use std::sync::Arc;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use trogon_key_custody::journal_generation::{JournalGenerationError, JournalGenerationRegistry};
use trogon_key_custody::journal_invalidation::{
    JournalInvalidationDenied, JournalInvalidationReceiver, JournalInvalidationWatch, JournalInvalidationWatchError,
};
use trogon_key_management::{KeyAdmissionView, UnwrapDek, WrapDek};

/// One tenant and one store. Provision the generation separately.
pub struct NativeJournalLeaseIssuer<K, M, R> {
    inventory: JournalLeaseInventory,
    custody: JournalGenerationCustody<K, M>,
    key: XKey,
    history: R,
}

impl<C, H, T, V, M, R> NativeJournalLeaseIssuer<KeyCustodyTokenSetKeySeries<C, H, T, V>, M, R>
where
    C: CurrentTokenSetKey + Clone + 'static,
    H: TokenSetKeyHistory + Clone + 'static,
    T: TenantKeyTierSource + Clone + 'static,
    V: KeyAdmissionView + Clone + 'static,
    M: WrapDek + UnwrapDek<Error = <M as WrapDek>::Error> + Clone + Send + Sync + 'static,
    R: RetainedJournalHistory,
{
    pub fn new(
        inventory: JournalLeaseInventory,
        custody: JournalGenerationCustody<KeyCustodyTokenSetKeySeries<C, H, T, V>, M>,
        key: XKey,
        history: R,
    ) -> Result<Self, JournalIssuerError> {
        if history.series() != custody.series()
            || inventory.tenant.as_str() != custody.tenant().as_str()
            || inventory.store != custody.journal()
        {
            return Err(JournalIssuerError::Scope);
        }
        key.seal(&[], &XKey::new()).map_err(|_| JournalIssuerError::Key)?;
        Ok(Self {
            inventory,
            custody,
            key,
            history,
        })
    }

    /// Use distinct authenticated connections for issuing and monitoring.
    /// The callback runs only after the subscription has flushed and both
    /// sources of authority still confirm this generation.
    pub async fn serve(
        self,
        client: Client,
        monitor: Client,
        limit: AdmissionLimit,
        shutdown: CancellationToken,
        ready: impl FnOnce(),
    ) -> Result<(), JournalIssuerError> {
        let watch = tokio::select! {
            biased;
            () = shutdown.cancelled() => return Ok(()),
            result = JournalInvalidationWatch::bind(jetstream::new(monitor), self.inventory.store, self.custody.series().clone()) => result?,
        };
        let receiver = watch.subscribe();
        tokio::select! {
            biased;
            () = shutdown.cancelled() => Ok(()),
            result = watch.run(shutdown.child_token()) => {
                result?;
                Err(JournalIssuerError::Withdrawn)
            }
            result = self.start(client, receiver, limit, shutdown.child_token(), ready) => result,
        }
    }

    async fn start(
        self,
        client: Client,
        mut receiver: JournalInvalidationReceiver,
        limit: AdmissionLimit,
        shutdown: CancellationToken,
        ready: impl FnOnce(),
    ) -> Result<(), JournalIssuerError> {
        let pinned = loop {
            match receiver.require_ready() {
                Ok(snapshot) => break snapshot,
                Err(JournalInvalidationDenied::NotReady) => receiver.changed().await?,
                Err(error) => return Err(error.into()),
            }
        };
        let mut health = receiver.clone();
        let run = async {
            let registry =
                JournalGenerationRegistry::bind(jetstream::new(client.clone()), self.inventory.store).await?;
            let series = self.custody.series().clone();
            let current = registry.current(&series).await?;
            let prove = || proof::prove(&self.custody, &self.history, &registry, &current);
            prove().await?;
            let (authority, backend) = watch::channel(());
            let grants = Arc::new(JournalLeaseGrants::from_watch(
                self.inventory.tenant,
                self.inventory.store,
                self.inventory.capacity,
                receiver.clone(),
                backend,
            )?);
            let serve = async {
                for scope in self.inventory.scopes {
                    grants.install(scope)?;
                }
                let server = JournalLeaseServer::bind(
                    client,
                    self.custody.clone(),
                    registry.clone(),
                    grants.clone(),
                    self.key,
                    limit,
                )
                .await?;
                let confirmed = registry.current(&series).await?;
                if confirmed.key_ref() != current.key_ref()
                    || confirmed.wraps() != current.wraps()
                    || receiver.require_ready()? != pinned
                {
                    return Err(JournalIssuerError::Withdrawn);
                }
                grants.advertised_revision()?;
                ready();
                server.run(shutdown).await.map_err(JournalIssuerError::Server)
            };
            tokio::select! {
                biased;
                failure = async {
                    loop {
                        tokio::time::sleep(PROOF_INTERVAL).await;
                        if let Err(error) = prove().await {
                            drop(authority);
                            break error;
                        }
                    }
                } => Err(failure),
                result = serve => result,
            }
        };
        tokio::select! {
            biased;
            () = async {
                while !health.authority_changed(pinned.health_generation()) {
                    if health.changed().await.is_err() { break; }
                }
            } => Err(JournalIssuerError::Withdrawn),
            result = run => result,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum JournalIssuerError {
    #[error("journal lease inventory and custody disagree")]
    Scope,
    #[error("journal issuer requires a private curve key")]
    Key,
    #[error("journal authority was withdrawn")]
    Withdrawn,
    #[error("journal backend reconciliation timed out")]
    Timeout,
    #[error("journal retained history is unavailable")]
    Backend(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error(transparent)]
    Watch(#[from] JournalInvalidationWatchError),
    #[error(transparent)]
    Denied(#[from] JournalInvalidationDenied),
    #[error(transparent)]
    Registry(#[from] JournalGenerationError),
    #[error(transparent)]
    Custody(#[from] JournalGenerationCustodyError),
    #[error(transparent)]
    Grants(#[from] JournalLeaseAccessError),
    #[error(transparent)]
    Server(#[from] JournalLeaseServerError),
}
