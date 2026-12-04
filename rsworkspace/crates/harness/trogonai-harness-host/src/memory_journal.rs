//! Observable in-memory implementation of the opaque journal contract.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_types::UnixMillis;
use trogonai_harness_types::hash::ContentHash;

use crate::authority::{Authority, ClaimKind, Transaction};
use crate::handoff::{
    ClaimAccess, ClaimRequest, HandoffError, HandoffStore, RecoveryTarget, Settlement, WorkerAdmissionId,
    WorkerAdmissionReceipt, WorkerAdmissionRequest, WorkerAdmissionStatus, WorkerClaim,
};
use crate::journal::{
    JournalCursor, JournalEpoch, JournalId, JournalLoad, JournalStore, JournalStoreError, LoadBounds,
};
use crate::{CancelToken, Clock};

use crate::scope_lifecycle::{ScopeAdminError, ScopeAdminStore, ScopeChange, ScopeChangeReceipt, ScopeStatus};

/// A journal's records and the worker authority decided over them.
#[derive(Debug)]
struct StoredJournal {
    cursor: JournalCursor,
    snapshot: Option<Vec<u8>>,
    events: Vec<Vec<u8>>,
    last_append: Option<(JournalCursor, Vec<u8>)>,
    authority: Authority,
    /// Cancelled, and replaced, whenever the authority or epoch changes.
    changed: CancelToken,
}

impl Default for StoredJournal {
    fn default() -> Self {
        Self {
            cursor: JournalCursor::INITIAL,
            snapshot: None,
            events: Vec::new(),
            last_append: None,
            authority: Authority::default(),
            changed: CancelToken::new(),
        }
    }
}

impl StoredJournal {
    /// The snapshot and tail, refused past `bounds`.
    fn load(&self, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        let bytes = self
            .events
            .iter()
            .try_fold(self.snapshot.as_ref().map_or(0, Vec::len), |sum, event| {
                sum.checked_add(event.len())
            })
            .ok_or(JournalStoreError::TooLarge)?;
        if bytes > bounds.bytes() || self.events.len() > bounds.events() {
            return Err(JournalStoreError::TooLarge);
        }
        Ok(self.prefix())
    }

    fn prefix(&self) -> JournalLoad {
        JournalLoad {
            cursor: self.cursor,
            snapshot: self.snapshot.clone(),
            events: self.events.clone(),
        }
    }

    /// Keeps a decision's authority, moving to the writer epoch it left.
    fn commit(&mut self, authority: Authority, epoch: JournalEpoch) {
        if epoch != self.cursor.epoch {
            // A new writer epoch fences every older append retry.
            self.cursor.epoch = epoch;
            self.last_append = None;
        }
        self.authority = authority;
        self.notify();
    }

    /// Starts a decision on this journal's authority at `now`.
    fn transaction<'a>(
        &self,
        id: &'a JournalId,
        prefix: Option<&'a JournalLoad>,
        now: Option<UnixMillis>,
    ) -> Transaction<'a> {
        Transaction::new(id, self.authority.clone(), self.cursor, prefix, now)
    }

    /// Wakes every revocation waiter to look again.
    fn notify(&mut self) {
        std::mem::take(&mut self.changed).cancel();
    }
}

/// An operation whose next durable change a fixture can make fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Fault {
    Append,
    Claim,
    Settlement,
    Start,
    RecoveryTarget,
}

/// Where an injected failure loses the operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Failure {
    /// Nothing is written.
    BeforeWrite,
    /// The change is durable, but its acknowledgement is lost.
    AfterWrite,
}

#[derive(Debug, Default)]
struct MemoryState {
    journals: BTreeMap<JournalId, StoredJournal>,
    blobs: HashMap<(JournalId, ContentHash), Vec<u8>>,
    faults: HashMap<Fault, Failure>,
}

/// A shared opaque journal store for embedding and adversarial restart fixtures.
#[derive(Clone)]
pub struct MemoryJournalStore {
    state: Arc<Mutex<MemoryState>>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for MemoryJournalStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("MemoryJournalStore").finish_non_exhaustive()
    }
}

impl Default for MemoryJournalStore {
    fn default() -> Self {
        Self::with_clock(Arc::new(crate::fixed_clock::FixedClock::new()))
    }
}

impl MemoryJournalStore {
    /// Uses the host authority clock for claims and every claimed write.
    #[must_use]
    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self {
            state: Arc::new(Mutex::new(MemoryState::default())),
            clock,
        }
    }

    /// Forgets every stored blob, as a store that lost them would.
    pub fn discard_blobs(&self) {
        self.lock().blobs.clear();
    }

    /// Fences existing writers without losing their durable prefix.
    pub fn takeover(&self, id: &JournalId) -> Result<JournalCursor, JournalStoreError> {
        let mut state = self.lock();
        let journal = state.journals.entry(id.clone()).or_default();
        journal.cursor.epoch = journal.cursor.epoch.successor()?;
        journal.notify();
        Ok(journal.cursor)
    }

    /// Makes the next append fail before writing anything.
    pub fn fail_next_append(&self) {
        self.inject(Fault::Append, Failure::BeforeWrite);
    }

    /// Makes the next append durable, then loses its acknowledgement.
    pub fn fail_next_append_after_write(&self) {
        self.inject(Fault::Append, Failure::AfterWrite);
    }

    /// Makes the next claim fail before durable acknowledgement.
    pub fn fail_next_claim(&self) {
        self.inject(Fault::Claim, Failure::BeforeWrite);
    }

    /// Persists the next claim, then loses its acknowledgement.
    pub fn fail_next_claim_after_write(&self) {
        self.inject(Fault::Claim, Failure::AfterWrite);
    }

    /// Persists the next settlement, then loses its acknowledgement.
    pub fn fail_next_settlement_after_write(&self) {
        self.inject(Fault::Settlement, Failure::AfterWrite);
    }

    /// Makes the next invocation start fail before persisting execution admission.
    pub fn fail_next_start(&self) {
        self.inject(Fault::Start, Failure::BeforeWrite);
    }

    /// Persists execution admission, then loses its acknowledgement.
    pub fn fail_next_start_after_write(&self) {
        self.inject(Fault::Start, Failure::AfterWrite);
    }

    /// Persists a repair target, then loses its acknowledgement.
    pub fn fail_next_recovery_target_after_write(&self) {
        self.inject(Fault::RecoveryTarget, Failure::AfterWrite);
    }

    fn inject(&self, fault: Fault, failure: Failure) {
        self.lock().faults.insert(fault, failure);
    }

    /// The authority clock as one decision samples it.
    fn sample(&self) -> Option<UnixMillis> {
        UnixMillis::from_system_time(self.clock.now())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemoryState> {
        self.state.lock().expect("journal store poisoned")
    }

    /// Runs one authority decision on `id`, keeping what it changed. An
    /// armed `fault` fires on the first decision that succeeds by changing
    /// state, and stays armed through refusals and exact retries.
    fn decide_in<T, E>(
        &self,
        state: &mut MemoryState,
        id: &JournalId,
        prefix: bool,
        fault: Option<Fault>,
        decide: impl FnOnce(&mut Transaction<'_>) -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<JournalStoreError>,
    {
        let journal = state.journals.entry(id.clone()).or_default();
        let prefix = prefix.then(|| journal.prefix());
        let mut transaction = journal.transaction(id, prefix.as_ref(), self.sample());
        let result = decide(&mut transaction);
        let (authority, epoch, changed) = transaction.into_parts();
        if !changed {
            return result;
        }
        let failure = fault
            .filter(|_| result.is_ok())
            .and_then(|fault| state.faults.remove(&fault));
        if failure == Some(Failure::BeforeWrite) {
            return Err(JournalStoreError::Unavailable.into());
        }
        state
            .journals
            .get_mut(id)
            .expect("the decision's journal exists")
            .commit(authority, epoch);
        if failure == Some(Failure::AfterWrite) {
            return Err(JournalStoreError::Unavailable.into());
        }
        result
    }

    /// Locks the store and runs one authority decision on `id`.
    fn decide<T, E>(
        &self,
        id: &JournalId,
        prefix: bool,
        fault: Option<Fault>,
        decide: impl FnOnce(&mut Transaction<'_>) -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<JournalStoreError>,
    {
        self.decide_in(&mut self.lock(), id, prefix, fault, decide)
    }

    /// Reads `id`'s authority, which is empty for a journal never written.
    fn inspect<T>(&self, id: &JournalId, read: impl FnOnce(&Authority) -> T) -> T {
        let state = self.lock();
        match state.journals.get(id) {
            Some(journal) => read(&journal.authority),
            None => read(&Authority::default()),
        }
    }

    /// Confirms `claim` without waiting on a store another caller holds.
    fn confirm_in(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
    ) -> Result<std::sync::MutexGuard<'_, MemoryState>, HandoffError> {
        let mut state = self
            .state
            .try_lock()
            .map_err(|_| HandoffError::Storage(JournalStoreError::Unavailable))?;
        self.decide_in(&mut state, claim.journal_id(), false, None, |transaction| {
            transaction.confirm(claim, access)
        })?;
        Ok(state)
    }

    /// The effect-boundary check, which keeps the clock it saw. A check
    /// revokes nothing, so it wakes no revocation waiter.
    fn check_in(&self, state: &mut MemoryState, claim: &WorkerClaim, access: ClaimAccess) -> Result<(), HandoffError> {
        let journal = state.journals.entry(claim.journal_id().clone()).or_default();
        let mut transaction = journal.transaction(claim.journal_id(), None, self.sample());
        let current = transaction.current(claim, access);
        journal.authority = transaction.into_parts().0;
        current
    }

    /// A claimed write: `write` runs only while `claim` is current, under the
    /// same lock its authority was checked with.
    fn claimed<T>(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        write: impl FnOnce(&mut MemoryState) -> Result<T, JournalStoreError>,
    ) -> Result<T, JournalStoreError> {
        let mut state = self.lock();
        self.check_in(&mut state, claim, ClaimAccess::Journal)
            .map_err(|_| JournalStoreError::Fenced)?;
        if expected.epoch != claim.epoch() {
            return Err(JournalStoreError::Fenced);
        }
        write(&mut state)
    }

    fn claim_as(&self, request: ClaimRequest, kind: ClaimKind) -> Result<WorkerClaim, HandoffError> {
        let id = request.journal_id.clone();
        self.decide(&id, false, Some(Fault::Claim), |transaction| {
            transaction.claim(request, kind)
        })
    }
}

fn append_locked(
    state: &mut MemoryState,
    id: &JournalId,
    expected: JournalCursor,
    event: &[u8],
) -> Result<JournalCursor, JournalStoreError> {
    let failure = state.faults.remove(&Fault::Append);
    let journal = state.journals.entry(id.clone()).or_default();
    if expected.epoch != journal.cursor.epoch {
        return Err(JournalStoreError::Fenced);
    }
    if let Some((previous, bytes)) = &journal.last_append
        && *previous == expected
    {
        return if bytes == event {
            Ok(expected.successor()?)
        } else {
            Err(JournalStoreError::ConflictingAppend)
        };
    }
    if expected != journal.cursor {
        return Err(JournalStoreError::Fenced);
    }
    if failure == Some(Failure::BeforeWrite) {
        return Err(JournalStoreError::Unavailable);
    }
    let receipt = expected.successor()?;
    journal.events.push(event.to_vec());
    journal.last_append = Some((expected, event.to_vec()));
    journal.cursor = receipt;
    if failure == Some(Failure::AfterWrite) {
        return Err(JournalStoreError::Unavailable);
    }
    Ok(receipt)
}

fn checkpoint_locked(
    state: &mut MemoryState,
    id: &JournalId,
    expected: JournalCursor,
    snapshot: &[u8],
) -> Result<(), JournalStoreError> {
    let journal = state.journals.entry(id.clone()).or_default();
    if journal.cursor != expected {
        return Err(JournalStoreError::Fenced);
    }
    journal.snapshot = Some(snapshot.to_vec());
    journal.events.clear();
    Ok(())
}

#[async_trait]
impl JournalStore for MemoryJournalStore {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        self.lock().journals.entry(id.clone()).or_default().load(bounds)
    }

    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        let mut state = self.lock();
        append_locked(&mut state, id, expected, event)
    }

    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        let mut state = self.lock();
        checkpoint_locked(&mut state, id, expected, snapshot)
    }

    async fn put_blob(&self, id: &JournalId, digest: &ContentHash, bytes: &[u8]) -> Result<(), JournalStoreError> {
        let mut state = self.lock();
        state.blobs.insert((id.clone(), *digest), bytes.to_vec());
        Ok(())
    }

    async fn get_blob(&self, id: &JournalId, digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        let state = self.lock();
        Ok(state.blobs.get(&(id.clone(), *digest)).cloned())
    }

    async fn put_blob_at_epoch(
        &self,
        id: &JournalId,
        epoch: JournalEpoch,
        digest: &ContentHash,
        bytes: &[u8],
    ) -> Result<(), JournalStoreError> {
        let mut state = self.lock();
        if state.journals.entry(id.clone()).or_default().cursor.epoch != epoch {
            return Err(JournalStoreError::Fenced);
        }
        if ContentHash::of(bytes) != *digest {
            return Err(JournalStoreError::Invalid);
        }
        state.blobs.insert((id.clone(), *digest), bytes.to_vec());
        Ok(())
    }

    async fn get_blob_at_epoch(
        &self,
        id: &JournalId,
        epoch: JournalEpoch,
        digest: &ContentHash,
    ) -> Result<Option<Vec<u8>>, JournalStoreError> {
        let mut state = self.lock();
        if state.journals.entry(id.clone()).or_default().cursor.epoch != epoch {
            return Err(JournalStoreError::Fenced);
        }
        Ok(state.blobs.get(&(id.clone(), *digest)).cloned())
    }
}

#[async_trait]
impl HandoffStore for MemoryJournalStore {
    async fn scope_status(&self, journal: &JournalId) -> Result<ScopeStatus, HandoffError> {
        Ok(self.inspect(journal, Authority::scope_status))
    }

    async fn prepare_worker_admission(
        &self,
        request: WorkerAdmissionRequest,
    ) -> Result<WorkerAdmissionReceipt, HandoffError> {
        self.decide(request.source.journal_id(), true, None, |transaction| {
            transaction.prepare(&request)
        })
    }

    async fn admit_worker_admission(&self, admission: &WorkerAdmissionReceipt) -> Result<WorkerClaim, HandoffError> {
        self.decide(
            admission.request().source.journal_id(),
            true,
            Some(Fault::Claim),
            |transaction| transaction.admit(admission),
        )
    }

    async fn worker_admission(
        &self,
        journal: &JournalId,
        id: &WorkerAdmissionId,
    ) -> Result<Option<WorkerAdmissionStatus>, HandoffError> {
        self.inspect(journal, |authority| authority.worker_admission(journal, id))
    }

    async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.claim_as(request, ClaimKind::Execution)
    }

    async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.claim_as(request, ClaimKind::Terminal)
    }

    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.decide(claim.journal_id(), false, Some(Fault::Start), |transaction| {
            transaction.start(claim)
        })
    }

    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.check_in(&mut self.lock(), claim, ClaimAccess::Execution)
    }

    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.check_in(&mut self.lock(), claim, ClaimAccess::Journal)
    }

    async fn confirm_claim(&self, claim: &WorkerClaim, access: ClaimAccess) -> Result<(), HandoffError> {
        self.confirm_in(claim, access).map(drop)
    }

    async fn load_claimed(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
        bounds: LoadBounds,
    ) -> Result<JournalLoad, HandoffError> {
        let state = self.confirm_in(claim, access)?;
        let journal = state.journals.get(claim.journal_id()).ok_or(HandoffError::Fenced)?;
        Ok(journal.load(bounds)?)
    }

    async fn revoked(&self, claim: &WorkerClaim) {
        loop {
            let changed = {
                let mut state = self.lock();
                let journal = state.journals.entry(claim.journal_id().clone()).or_default();
                if journal
                    .authority
                    .revokes(claim.journal_id(), journal.cursor.epoch, claim)
                {
                    return;
                }
                journal.changed.clone()
            };
            changed.cancelled().await;
        }
    }

    async fn recovery_target(
        &self,
        claim: &WorkerClaim,
        proposed: RecoveryTarget,
    ) -> Result<RecoveryTarget, HandoffError> {
        self.decide(claim.journal_id(), false, Some(Fault::RecoveryTarget), |transaction| {
            transaction.recovery_target(claim, proposed)
        })
    }

    async fn bound_recovery_target(&self, claim: &WorkerClaim) -> Result<Option<RecoveryTarget>, HandoffError> {
        self.inspect(claim.journal_id(), |authority| {
            authority.bound_recovery_target(claim.journal_id(), claim)
        })
    }

    async fn settle(&self, claim: &WorkerClaim, outcome: Settlement) -> Result<(), HandoffError> {
        self.decide(claim.journal_id(), false, Some(Fault::Settlement), |transaction| {
            transaction.settle(claim, outcome)
        })
    }

    async fn settlement(&self, claim: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        Ok(self.inspect(claim.journal_id(), |authority| {
            authority.settlement(claim.journal_id(), claim)
        }))
    }

    async fn append_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.claimed(claim, expected, |state| {
            append_locked(state, claim.journal_id(), expected, event)
        })
    }

    async fn checkpoint_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.claimed(claim, expected, |state| {
            checkpoint_locked(state, claim.journal_id(), expected, snapshot)
        })
    }
}

#[async_trait]
impl ScopeAdminStore for MemoryJournalStore {
    async fn change_scope(
        &self,
        journal: &JournalId,
        change: ScopeChange,
    ) -> Result<ScopeChangeReceipt, ScopeAdminError> {
        self.decide(journal, false, None, |transaction| transaction.change_scope(change))
    }
}

#[cfg(test)]
mod tests;
