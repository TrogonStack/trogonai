//! Attempts whose backend resource the worker lost, which it reports to the broker until they settle.

use std::collections::BTreeSet;
use std::future::Future;

use rusqlite::{OptionalExtension, TransactionBehavior};
use trogon_sandbox_contract::{CancelIntent, DispatchAttemptId, LeaseAttemptIdentity, LeaseId, ProviderLease};

use super::AttemptLedger;
use crate::attempt_ledger_storage::write_state;
use crate::constants::{ATTEMPT_OF_LEASE, LOST_ATTEMPTS};
use crate::{Adoption, AttemptLedgerError, AttemptPhase, CleanupState, LostBackend};

impl AttemptLedger {
    /// The attempts a worker reports lost: every started allocation queued for cleanup, whether a restart, a loss or
    /// the broker queued it.
    pub async fn lost_leases(&self) -> Result<Vec<CleanupState>, AttemptLedgerError> {
        self.check_backing_file()?;
        let database = self.database.lock().await;
        let mut query = database.prepare(LOST_ATTEMPTS)?;
        let attempts = query
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        attempts
            .into_iter()
            .map(|attempt| {
                let attempt = DispatchAttemptId::new(attempt).map_err(AttemptLedgerError::InvalidAttemptId)?;
                self.read(&database, &attempt)?
                    .ok_or(AttemptLedgerError::AttemptDisappeared)
            })
            .collect()
    }

    /// Queues the attempt `lease` runs under for cleanup because the worker lost it, and returns its identity. A
    /// [`LostBackend::Gone`] backend is also recorded as torn down, so a release confirms without running the
    /// teardown again; its receipt stays for the record. Returns `None` when the ledger holds no unfinished attempt
    /// for `lease`.
    ///
    /// Waits for an in-flight dispatch or cleanup of the lease to finish, so it must not be called from inside the
    /// `allocate` or `teardown` callback of one.
    pub async fn record_lease_lost(
        &self,
        lease: &LeaseId,
        backend: LostBackend,
    ) -> Result<Option<LeaseAttemptIdentity>, AttemptLedgerError> {
        self.mark_lost(lease, None, backend, false).await
    }

    /// Queues the exact assignment for cleanup. An operation that completes after its assignment
    /// has changed cannot retire the lease's current assignment.
    pub async fn record_attempt_lost(
        &self,
        identity: &LeaseAttemptIdentity,
        backend: LostBackend,
    ) -> Result<bool, AttemptLedgerError> {
        self.validate(identity)?;
        Ok(self
            .mark_lost(&identity.lease_id, Some(identity), backend, false)
            .await?
            .is_some())
    }

    /// Queues the exact attempt as lost and tears down its backend under the same gate as broker cleanup.
    /// An already cleaned or stale attempt does not run teardown. A failed teardown keeps the backend unknown.
    pub async fn teardown_lost_attempt<F, Fut, E>(&self, identity: &LeaseAttemptIdentity, teardown: F) -> Result<(), E>
    where
        F: FnOnce(CleanupState) -> Fut,
        Fut: Future<Output = Result<(), E>>,
        E: From<AttemptLedgerError>,
    {
        self.validate(identity)?;
        let lease = &identity.lease_id;
        let _gate = self.gate(lease).lock_owned().await;
        let state = self
            .mark_lost_under_gate(lease, Some(identity), LostBackend::Unknown, false)
            .await?;
        if let Some(state) = state.filter(|state| state.allocation_started && !state.backend_cleaned) {
            teardown(state).await?;
            self.mark_lost_under_gate(lease, Some(identity), LostBackend::Gone, false)
                .await?;
        }
        Ok(())
    }

    /// Recovers the ready attempts a restart found, before the worker serves anything: `adopt` looks for the backend
    /// resource each receipt names and serves its lease again, or says why it cannot, and each one it cannot serve is
    /// recorded lost so the broker ends its lease. A ready attempt that cannot be adopted at all is recorded lost
    /// with its backend unknown. An error from `adopt` stops the recovery and leaves the attempts it has not reached
    /// ready for the next start. Returns the adopted leases.
    pub async fn adopt_ready<E, F, Fut>(&self, mut adopt: F) -> Result<BTreeSet<LeaseId>, E>
    where
        E: From<AttemptLedgerError>,
        F: FnMut(CleanupState, ProviderLease) -> Fut,
        Fut: Future<Output = Result<Adoption, E>>,
    {
        let mut adopted = BTreeSet::new();
        for state in self.try_states().await? {
            if state.phase != AttemptPhase::Ready {
                continue;
            }
            let lease = state.identity.lease_id.clone();
            let found = match state.receipt.clone() {
                Some(receipt) if state.adoptable() => adopt(state, receipt).await?,
                _ => Adoption::Lost(LostBackend::Unknown),
            };
            match found {
                Adoption::Adopted => {
                    adopted.insert(lease);
                }
                Adoption::Lost(backend) => {
                    tracing::warn!(provider = ?self.provider, lease_id = %lease, ?backend, "reporting a lease lost on restart");
                    self.record_lease_lost(&lease, backend).await?;
                }
            }
        }
        Ok(adopted)
    }

    /// Queues for cleanup every ready attempt whose lease is not in `adopted`, because a recovery that adopted
    /// what it found left them without a backend resource it can vouch for. Returns the identities it queued.
    pub async fn record_unadopted_lost(
        &self,
        adopted: &BTreeSet<LeaseId>,
    ) -> Result<Vec<LeaseAttemptIdentity>, AttemptLedgerError> {
        let unadopted: Vec<LeaseId> = self
            .try_states()
            .await?
            .into_iter()
            .filter(|state| state.phase == AttemptPhase::Ready && !adopted.contains(&state.identity.lease_id))
            .map(|state| state.identity.lease_id)
            .collect();
        let mut queued = Vec::new();
        for lease in unadopted {
            if let Some(identity) = self.mark_lost(&lease, None, LostBackend::Unknown, true).await? {
                queued.push(identity);
            }
        }
        Ok(queued)
    }

    /// Marks the lost attempt `identity` cleaned once the broker no longer needs its cleanup, when its backend was
    /// recorded gone and it is queued for a release. Returns whether it did. An attempt whose backend may still
    /// exist, or that a purge escalated, is left for the cleanup that tears it down.
    pub async fn settle_lost(&self, identity: &LeaseAttemptIdentity) -> Result<bool, AttemptLedgerError> {
        self.validate(identity)?;
        self.check_backing_file()?;
        let mut database = self.database.lock().await;
        let tx = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(mut state) = self.read(&tx, &identity.target.attempt_id)? else {
            return Ok(false);
        };
        if !(state.identity == *identity
            && state.phase == AttemptPhase::CleanupRequested
            && state.backend_cleaned
            && state.intent == CancelIntent::Release)
        {
            return Ok(false);
        }
        state.phase = AttemptPhase::Cleaned;
        state.receipt = None;
        write_state(&tx, &state)?;
        tx.commit()?;
        Ok(true)
    }

    /// Queues the attempt of `lease` for cleanup under its gate. With `ready_only`, only a ready attempt is queued.
    async fn mark_lost(
        &self,
        lease: &LeaseId,
        expected: Option<&LeaseAttemptIdentity>,
        backend: LostBackend,
        ready_only: bool,
    ) -> Result<Option<LeaseAttemptIdentity>, AttemptLedgerError> {
        let _gate = self.gate(lease).lock_owned().await;
        Ok(self
            .mark_lost_under_gate(lease, expected, backend, ready_only)
            .await?
            .map(|state| state.identity))
    }

    async fn mark_lost_under_gate(
        &self,
        lease: &LeaseId,
        expected: Option<&LeaseAttemptIdentity>,
        backend: LostBackend,
        ready_only: bool,
    ) -> Result<Option<CleanupState>, AttemptLedgerError> {
        self.check_backing_file()?;
        let mut database = self.database.lock().await;
        let tx = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let attempt: Option<String> = tx
            .query_row(ATTEMPT_OF_LEASE, [lease.as_str()], |row| row.get(0))
            .optional()?;
        let Some(attempt) = attempt else {
            return Ok(None);
        };
        let attempt = DispatchAttemptId::new(attempt).map_err(AttemptLedgerError::InvalidAttemptId)?;
        let Some(mut state) = self.read(&tx, &attempt)? else {
            return Ok(None);
        };
        if expected.is_some_and(|identity| state.identity != *identity)
            || state.phase == AttemptPhase::Cleaned
            || (ready_only && state.phase != AttemptPhase::Ready)
        {
            return Ok(None);
        }
        state.phase = AttemptPhase::CleanupRequested;
        if backend == LostBackend::Gone {
            state.backend_cleaned = true;
        }
        write_state(&tx, &state)?;
        tx.commit()?;
        Ok(Some(state))
    }
}
