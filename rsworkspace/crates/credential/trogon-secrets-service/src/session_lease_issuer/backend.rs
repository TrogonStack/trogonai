//! Production [`SessionLeaseBackendReconciliation`] for the Session lease issuer.
//!
//! [`SessionLeaseBackend`] proves the pinned registry generation still unwraps
//! under live Key Custody, then retains a readiness watch sender for the serving
//! lifetime. A bounded loop re-reads the registry and re-unwraps until the
//! receiver is dropped, a rotation is observed, custody refuses, or a check
//! times out. Any of those withdraws readiness so the issuer fails closed.
//!
//! `NativeSessionLeaseIssuer::serve` calls [`SessionLeaseBackendReconciliation::reconcile`] after
//! invalidation catch-up, pins the returned `watch::Receiver` on
//! [`crate::session_lease_access::SessionLeaseGrants::with_backend`], and stops
//! on `Receiver::changed`. Factory, TLS clients, invalidation watches, and
//! `main` stay with other owners. The trait returns only a receiver, so the
//! monitor runs as a task bounded by `Sender::closed` rather than a detached
//! unbounded loop.

use std::sync::Arc;
use std::time::Duration;
use trogon_session_store::{OldestRetainedSessionGenerationError, OldestRetainedSessionGenerationReader};

use tokio::sync::watch;
use trogon_key_custody::session_generation::{
    SessionGeneration, SessionGenerationCustody as SessionGenerationCustodyPort, SessionGenerationError,
    SessionGenerationRegistry,
};
use trogon_key_management::{KeyAdmissionView, UnwrapDek, WrapDek};
use trogon_sealing::{DataKeyRef, ShareWraps};

use crate::broker_token_envelope::{
    CurrentTokenSetKey, KeyCustodyTokenSetKeySeries, TenantKeyTierSource, TokenSetKeyHistory,
};
use crate::session_generation_custody::{SessionGenerationCustody, SessionGenerationCustodyError};

use super::SessionLeaseBackendReconciliation;

/// Upper bound on the interval between backend checks.
const MAX_RECONCILE_INTERVAL: Duration = Duration::from_secs(54);
const DEFAULT_RECONCILE_INTERVAL: Duration = Duration::from_secs(30);
const DEFAULT_RECONCILE_TIMEOUT: Duration = Duration::from_secs(5);

/// Live Key Custody proof that the Session series' current generation still unwraps.
///
/// Construction binds one [`SessionGenerationCustody`] and the already-open
/// [`SessionGenerationRegistry`]. [`SessionLeaseBackendReconciliation::reconcile`]
/// refuses anything but the exact current key reference and wraps, then keeps
/// re-checking at the configured interval until the returned receiver is dropped.
#[derive(Clone)]
pub struct SessionLeaseBackend<K, M> {
    custody: SessionGenerationCustody<K, M>,
    registry: SessionGenerationRegistry,
    history: History,
    interval: Duration,
    timeout: Duration,
}

#[derive(Clone)]
enum History {
    Protected(Arc<OldestRetainedSessionGenerationReader>),
    #[cfg(test)]
    Empty,
}

impl<C, H, T, V, M> SessionLeaseBackend<KeyCustodyTokenSetKeySeries<C, H, T, V>, M>
where
    C: CurrentTokenSetKey + Clone + 'static,
    H: TokenSetKeyHistory + Clone + 'static,
    T: TenantKeyTierSource + Clone + 'static,
    V: KeyAdmissionView + Clone + 'static,
    M: WrapDek + UnwrapDek<Error = <M as WrapDek>::Error> + Clone + Send + Sync + 'static,
{
    /// Binds custody and registry with the ADR-aligned reconcile schedule.
    pub fn new(
        custody: SessionGenerationCustody<KeyCustodyTokenSetKeySeries<C, H, T, V>, M>,
        registry: SessionGenerationRegistry,
        history: OldestRetainedSessionGenerationReader,
    ) -> Self {
        Self {
            custody,
            registry,
            history: History::Protected(Arc::new(history)),
            interval: DEFAULT_RECONCILE_INTERVAL,
            timeout: DEFAULT_RECONCILE_TIMEOUT,
        }
    }

    #[cfg(test)]
    fn empty_history(
        custody: SessionGenerationCustody<KeyCustodyTokenSetKeySeries<C, H, T, V>, M>,
        registry: SessionGenerationRegistry,
    ) -> Self {
        Self {
            custody,
            registry,
            history: History::Empty,
            interval: DEFAULT_RECONCILE_INTERVAL,
            timeout: DEFAULT_RECONCILE_TIMEOUT,
        }
    }

    /// Override the reconcile cadence. Refuses a zero bound or an interval above
    /// the 54-second issuer unwrap floor.
    pub fn with_schedule(mut self, interval: Duration, timeout: Duration) -> Result<Self, SessionLeaseBackendError> {
        if interval.is_zero()
            || timeout.is_zero()
            || interval > MAX_RECONCILE_INTERVAL
            || timeout > DEFAULT_RECONCILE_TIMEOUT
        {
            return Err(SessionLeaseBackendError::Schedule);
        }
        self.interval = interval;
        self.timeout = timeout;
        Ok(self)
    }

    async fn prove_pinned(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> Result<(), SessionLeaseBackendError> {
        let current = self
            .registry
            .current(self.custody.series())
            .await
            .map_err(SessionLeaseBackendError::Registry)?;
        if current.key_ref() != key_ref || current.wraps() != wraps {
            return Err(SessionLeaseBackendError::Rotated);
        }
        let history = match &self.history {
            History::Protected(reader) => {
                if reader.series() != self.custody.series() {
                    return Err(SessionLeaseBackendError::Rotated);
                }
                reader
                    .oldest_retained()
                    .await
                    .map_err(SessionLeaseBackendError::History)?
            }
            #[cfg(test)]
            History::Empty => None,
        };
        if let Some(oldest) = history {
            // Historical wraps may name earlier KEKs. They must still open
            // under current admission, without imposing today's wrapping set.
            if oldest.key_ref() != key_ref {
                drop(
                    self.custody
                        .lease_for_open(&self.registry, oldest.key_ref(), oldest.wraps())
                        .await
                        .map_err(SessionLeaseBackendError::Custody)?,
                );
            } else if oldest.wraps() != wraps {
                return Err(SessionLeaseBackendError::Rotated);
            }
        }
        SessionGenerationCustodyPort::verify(&self.custody, key_ref, wraps)
            .await
            .map_err(SessionLeaseBackendError::Custody)
    }

    async fn prove_within_timeout(
        &self,
        key_ref: &DataKeyRef,
        wraps: &ShareWraps,
    ) -> Result<(), SessionLeaseBackendError> {
        match tokio::time::timeout(self.timeout, self.prove_pinned(key_ref, wraps)).await {
            Ok(result) => result,
            Err(_) => Err(SessionLeaseBackendError::Timeout),
        }
    }
}

impl<C, H, T, V, M> SessionLeaseBackendReconciliation
    for SessionLeaseBackend<KeyCustodyTokenSetKeySeries<C, H, T, V>, M>
where
    C: CurrentTokenSetKey + Clone + 'static,
    H: TokenSetKeyHistory + Clone + 'static,
    T: TenantKeyTierSource + Clone + 'static,
    V: KeyAdmissionView + Clone + 'static,
    M: WrapDek + UnwrapDek<Error = <M as WrapDek>::Error> + Clone + Send + Sync + 'static,
{
    type Error = SessionLeaseBackendError;

    async fn reconcile(&self, generation: &SessionGeneration) -> Result<watch::Receiver<()>, Self::Error> {
        if generation.key_ref().series_id() != self.custody.series() {
            return Err(SessionLeaseBackendError::Rotated);
        }
        let key_ref = generation.key_ref().clone();
        let wraps = generation.wraps().clone();
        self.prove_within_timeout(&key_ref, &wraps).await?;

        let (sender, receiver) = watch::channel(());
        let backend = Clone::clone(self);
        // The trait returns only a receiver, so the retained sender and bounded
        // re-proof run as a task. Sender::closed ends it as soon as every
        // readiness receiver drops; failure withdraws via send_replace.
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    () = sender.closed() => break,
                    () = tokio::time::sleep(backend.interval) => {
                        let proof = tokio::select! {
                            biased;
                            () = sender.closed() => break,
                            result = backend.prove_within_timeout(&key_ref, &wraps) => result,
                        };
                        if proof.is_err() {
                            sender.send_replace(());
                            break;
                        }
                    }
                }
            }
        });
        Ok(receiver)
    }
}

/// Why production Session backend reconciliation refused or withdrew readiness.
#[derive(Debug, thiserror::Error)]
pub enum SessionLeaseBackendError {
    #[error(
        "Session backend checks require a positive interval up to 54 seconds and a positive timeout up to 5 seconds"
    )]
    Schedule,
    #[error("Session backend reconciliation requires the exact current registry generation")]
    Rotated,
    #[error("Session backend reconciliation timed out while proving the current generation")]
    Timeout,
    #[error("could not verify retained Session history")]
    History(#[source] OldestRetainedSessionGenerationError),
    #[error("Session generation custody refused the current or oldest retained generation")]
    Custody(#[source] SessionGenerationCustodyError),
    #[error("Session generation registry refused the current generation")]
    Registry(#[source] SessionGenerationError),
}

#[cfg(test)]
mod tests;
