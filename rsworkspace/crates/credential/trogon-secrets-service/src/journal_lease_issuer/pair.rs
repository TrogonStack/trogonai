//! Supervise both managed journal issuers for one tenant.
//!
//! [`NativeJournalLeaseIssuers`] is the production Secrets service entry point
//! for the two independent [`super::NativeJournalLeaseIssuer`] instances that
//! cover `PROVIDER_PRIMARY_COMPLETIONS` and `PROVIDER_SENDER_RECOVERIES`.
//! Construction pins complementary stores under one tenant from explicit
//! authority inputs. Serving waits until both issuers are caught up before
//! announcing readiness, cancels the sibling on loss or withdrawal, and joins
//! both cleanly on shutdown.

#[cfg(test)]
mod tests;

use std::future::Future;

use async_nats::Client;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use trogon_key_custody::journal_generation::{JournalStore, RetainedJournalHistory};
use trogon_key_management::{KeyAdmissionView, UnwrapDek, WrapDek};

use super::{JournalIssuerError, JournalLeaseInventory, NativeJournalLeaseIssuer};
use crate::AdmissionLimit;
use crate::broker_token_envelope::{
    CurrentTokenSetKey, KeyCustodyTokenSetKeySeries, TenantKeyTierSource, TokenSetKeyHistory,
};

/// Dedicated issue and monitor connections for one journal issuer.
pub struct JournalLeaseIssuerConnections {
    pub issue: Client,
    pub monitor: Client,
}

/// Production entry point that serves both managed journal stores for one tenant.
pub struct NativeJournalLeaseIssuers<K, M, R> {
    primary: NativeJournalLeaseIssuer<K, M, R>,
    recoveries: NativeJournalLeaseIssuer<K, M, R>,
}

impl<C, H, T, V, M, R> NativeJournalLeaseIssuers<KeyCustodyTokenSetKeySeries<C, H, T, V>, M, R>
where
    C: CurrentTokenSetKey + Clone + 'static,
    H: TokenSetKeyHistory + Clone + 'static,
    T: TenantKeyTierSource + Clone + 'static,
    V: KeyAdmissionView + Clone + 'static,
    M: WrapDek + UnwrapDek<Error = <M as WrapDek>::Error> + Clone + Send + Sync + 'static,
    R: RetainedJournalHistory,
{
    /// Pin primary completions and sender recoveries under the same tenant.
    ///
    /// Both issuers must already be constructed from explicit inventory,
    /// custody, a service curve key and retained-history authority.
    pub fn new(
        primary: NativeJournalLeaseIssuer<KeyCustodyTokenSetKeySeries<C, H, T, V>, M, R>,
        recoveries: NativeJournalLeaseIssuer<KeyCustodyTokenSetKeySeries<C, H, T, V>, M, R>,
    ) -> Result<Self, JournalIssuerError> {
        require_pair(&primary.inventory, &primary.key, &recoveries.inventory, &recoveries.key)?;
        Ok(Self { primary, recoveries })
    }

    /// Serve both issuers until shutdown or until either stops.
    ///
    /// `ready` runs only after both issuers have caught up and confirmed
    /// authority. Loss or withdrawal on either side cancels the sibling.
    pub async fn serve(
        self,
        primary: JournalLeaseIssuerConnections,
        recoveries: JournalLeaseIssuerConnections,
        limit: AdmissionLimit,
        shutdown: CancellationToken,
        ready: impl FnOnce(),
    ) -> Result<(), JournalIssuerError> {
        let stop = shutdown.child_token();
        let (primary_ready_tx, primary_ready_rx) = oneshot::channel();
        let (recoveries_ready_tx, recoveries_ready_rx) = oneshot::channel();
        supervise_both(
            shutdown,
            stop.clone(),
            self.primary
                .serve(primary.issue, primary.monitor, limit, stop.clone(), move || {
                    let _ = primary_ready_tx.send(());
                }),
            self.recoveries
                .serve(recoveries.issue, recoveries.monitor, limit, stop, move || {
                    let _ = recoveries_ready_tx.send(());
                }),
            primary_ready_rx,
            recoveries_ready_rx,
            ready,
        )
        .await
    }
}

fn require_pair(
    primary: &JournalLeaseInventory,
    primary_key: &nkeys::XKey,
    recoveries: &JournalLeaseInventory,
    recovery_key: &nkeys::XKey,
) -> Result<(), JournalIssuerError> {
    if primary.tenant.as_str() != recoveries.tenant.as_str()
        || primary_key.public_key() == recovery_key.public_key()
        || primary.store != JournalStore::PrimaryCompletions
        || recoveries.store != JournalStore::SenderRecoveries
    {
        return Err(JournalIssuerError::Scope);
    }
    Ok(())
}

/// Coordinate readiness, sibling cancellation and shutdown for two issuer tasks.
async fn supervise_both<E>(
    shutdown: CancellationToken,
    stop: CancellationToken,
    primary: impl Future<Output = Result<(), E>>,
    recoveries: impl Future<Output = Result<(), E>>,
    primary_ready: oneshot::Receiver<()>,
    recoveries_ready: oneshot::Receiver<()>,
    ready: impl FnOnce(),
) -> Result<(), E> {
    tokio::pin!(primary);
    tokio::pin!(recoveries);

    let announced = async {
        if tokio::try_join!(primary_ready, recoveries_ready).is_ok() && !shutdown.is_cancelled() {
            ready();
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        biased;
        () = shutdown.cancelled() => {
            stop.cancel();
            settle(primary.await, recoveries.await)
        }
        result = &mut primary => {
            stop.cancel();
            settle(result, recoveries.await)
        }
        result = &mut recoveries => {
            stop.cancel();
            settle(primary.await, result)
        }
        () = announced => {
            stop.cancel();
            settle(primary.await, recoveries.await)
        }
    }
}

fn settle<E>(primary: Result<(), E>, recoveries: Result<(), E>) -> Result<(), E> {
    primary.and(recoveries)
}
