//! Observable in-memory implementation of the opaque journal contract.

use std::collections::{BTreeMap, HashMap};
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_types::UnixMillis;
use trogonai_harness_types::hash::ContentHash;

use crate::handoff::{
    ClaimAccess, ClaimRequest, HandoffError, HandoffStore, MAX_WORKER_ADMISSIONS, RecoveryTarget, Settlement,
    WorkerAdmissionId, WorkerAdmissionReceipt, WorkerAdmissionRequest, WorkerAdmissionStatus, WorkerClaim, WorkerId,
    worker_admission_fingerprint,
};
use crate::journal::{
    JournalCursor, JournalEpoch, JournalId, JournalLoad, JournalSequence, JournalStore, JournalStoreError, LoadBounds,
};
use crate::{CancelToken, Clock};

use crate::scope_lifecycle::{
    ScopeAdminError, ScopeAdminStore, ScopeChange, ScopeChangeReceipt, ScopeDisposition, ScopeGeneration, ScopeLedger,
    ScopeStatus,
};

#[derive(Debug)]
struct StoredJournal {
    cursor: JournalCursor,
    snapshot: Option<Vec<u8>>,
    events: Vec<Vec<u8>>,
    last_append: Option<(JournalCursor, Vec<u8>)>,
}

impl Default for StoredJournal {
    fn default() -> Self {
        Self {
            cursor: JournalCursor {
                epoch: JournalEpoch::new(NonZeroU64::MIN),
                sequence: JournalSequence::default(),
            },
            snapshot: None,
            events: Vec::new(),
            last_append: None,
        }
    }
}

#[derive(Debug)]
struct StoredClaim {
    claim: WorkerClaim,
    revoked: CancelToken,
    recoveries: usize,
    recovery_limit: usize,
    settlement: Option<Settlement>,
    terminal_repairs: usize,
    halted: bool,
    started: bool,
}

#[derive(Debug, Default)]
struct MemoryState {
    journals: BTreeMap<JournalId, StoredJournal>,
    blobs: HashMap<(JournalId, ContentHash), Vec<u8>>,
    claims: BTreeMap<JournalId, StoredClaim>,
    settlements: BTreeMap<(JournalId, JournalEpoch), (WorkerClaim, Settlement)>,
    receipts: BTreeMap<(JournalId, WorkerId), (ClaimRequest, WorkerClaim)>,
    recovery_targets: BTreeMap<(JournalId, JournalEpoch), (WorkerClaim, RecoveryTarget)>,
    admissions: BTreeMap<(JournalId, String), WorkerAdmissionStatus>,
    scopes: BTreeMap<JournalId, ScopeLedger>,
    claim_generations: BTreeMap<(JournalId, JournalEpoch), ScopeGeneration>,
    last_clock: Option<UnixMillis>,
    append_failure: Option<bool>,
    claim_failure: Option<bool>,
    settlement_failure: Option<bool>,
    start_failure: Option<bool>,
    recovery_target_failure: Option<bool>,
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
        Self::with_clock(Arc::new(crate::memory::FixedClock::new()))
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
        self.state.lock().expect("journal store poisoned").blobs.clear();
    }

    /// Fences existing writers without losing their durable prefix.
    pub fn takeover(&self, id: &JournalId) -> Result<JournalCursor, JournalStoreError> {
        let mut state = self.state.lock().expect("journal store poisoned");
        let journal = state.journals.entry(id.clone()).or_default();
        journal.cursor.epoch = journal.cursor.epoch.successor()?;
        let cursor = journal.cursor;
        if let Some(claim) = state.claims.get(id) {
            claim.revoked.cancel();
        }
        Ok(cursor)
    }

    /// Makes the next append fail before writing anything.
    pub fn fail_next_append(&self) {
        self.state.lock().expect("journal store poisoned").append_failure = Some(false);
    }

    /// Makes the next append durable, then loses its acknowledgement.
    pub fn fail_next_append_after_write(&self) {
        self.state.lock().expect("journal store poisoned").append_failure = Some(true);
    }

    /// Makes the next claim fail before durable acknowledgement.
    pub fn fail_next_claim(&self) {
        self.state.lock().expect("journal store poisoned").claim_failure = Some(false);
    }

    /// Persists the next claim, then loses its acknowledgement.
    pub fn fail_next_claim_after_write(&self) {
        self.state.lock().expect("journal store poisoned").claim_failure = Some(true);
    }

    /// Persists the next settlement, then loses its acknowledgement.
    pub fn fail_next_settlement_after_write(&self) {
        self.state.lock().expect("journal store poisoned").settlement_failure = Some(true);
    }

    /// Makes the next invocation start fail before persisting execution admission.
    pub fn fail_next_start(&self) {
        self.state.lock().expect("journal store poisoned").start_failure = Some(false);
    }

    /// Persists execution admission, then loses its acknowledgement.
    pub fn fail_next_start_after_write(&self) {
        self.state.lock().expect("journal store poisoned").start_failure = Some(true);
    }

    /// Persists a repair target, then loses its acknowledgement.
    pub fn fail_next_recovery_target_after_write(&self) {
        self.state
            .lock()
            .expect("journal store poisoned")
            .recovery_target_failure = Some(true);
    }

    fn claim_locked(&self, request: ClaimRequest, terminal: bool) -> Result<WorkerClaim, HandoffError> {
        let mut state = self.state.lock().expect("journal store poisoned");
        self.claim_state(&mut state, request, terminal, false)
    }

    fn claim_state(
        &self,
        state: &mut MemoryState,
        request: ClaimRequest,
        terminal: bool,
        admission: bool,
    ) -> Result<WorkerClaim, HandoffError> {
        let scope = state
            .scopes
            .get(&request.journal_id)
            .map_or_else(|| ScopeLedger::default().status(), ScopeLedger::status);
        if scope.disposition != ScopeDisposition::Active {
            return Err(HandoffError::Fenced);
        }
        let receipt_key = (request.journal_id.clone(), request.worker.clone());
        if let Some((previous, receipt)) = state.receipts.get(&receipt_key) {
            if previous != &request {
                return Err(HandoffError::Invalid);
            }
            if receipt.can_execute() == terminal {
                return Err(if terminal {
                    HandoffError::Invalid
                } else {
                    HandoffError::RecoveryExhausted
                });
            }
            if state
                .claim_generations
                .get(&(request.journal_id.clone(), receipt.epoch()))
                != Some(&scope.generation)
            {
                return Err(HandoffError::Fenced);
            }
            return Ok(receipt.clone());
        }
        if !admission
            && state.admissions.values().any(|record| {
                matches!(
                    record,
                    WorkerAdmissionStatus::Prepared(receipt)
                        if receipt.request().destination.journal_id == request.journal_id
                            && receipt.request().destination.worker == request.worker
                )
            })
        {
            return Err(HandoffError::AdmissionRequired);
        }
        let now = self.now(state)?;
        if request.deadline <= now {
            return Err(HandoffError::Invalid);
        }
        let previous = state.claims.get(&request.journal_id);
        if previous.is_some_and(|previous| previous.halted) {
            return Err(HandoffError::RecoveryExhausted);
        }
        if previous.map(|previous| previous.claim.epoch()) != request.predecessor {
            return Err(HandoffError::Fenced);
        }
        if let Some(previous) = previous
            && state
                .journals
                .get(&request.journal_id)
                .is_none_or(|journal| journal.cursor.epoch != previous.claim.epoch())
        {
            return Err(HandoffError::Fenced);
        }
        let (recoveries, recovery_limit) = match previous {
            Some(previous) if !matches!(previous.settlement, Some(Settlement::Completed | Settlement::Failed)) => (
                previous
                    .recoveries
                    .checked_add(1)
                    .ok_or(HandoffError::RecoveryExhausted)?,
                previous.recovery_limit.min(request.recovery_limit.get()),
            ),
            _ => (0, request.recovery_limit.get()),
        };
        if terminal {
            if recoveries <= recovery_limit {
                return Err(HandoffError::Invalid);
            }
        } else if recoveries > recovery_limit {
            return Err(HandoffError::RecoveryExhausted);
        }
        let inherited_target = previous
            .filter(|previous| !matches!(previous.settlement, Some(Settlement::Completed | Settlement::Failed)))
            .and_then(|previous| {
                state
                    .recovery_targets
                    .get(&(request.journal_id.clone(), previous.claim.epoch()))
            })
            .map(|(_, target)| target.clone());
        let terminal_repairs = if terminal {
            let attempts = previous.map_or(0, |previous| previous.terminal_repairs);
            if attempts >= crate::handoff::MAX_TERMINAL_REPAIRS {
                let epoch = state
                    .journals
                    .get(&request.journal_id)
                    .ok_or(HandoffError::Fenced)?
                    .cursor
                    .epoch
                    .successor()?;
                state
                    .journals
                    .get_mut(&request.journal_id)
                    .ok_or(HandoffError::Fenced)?
                    .cursor
                    .epoch = epoch;
                let previous = state.claims.get_mut(&request.journal_id).ok_or(HandoffError::Fenced)?;
                previous.halted = true;
                previous.revoked.cancel();
                return Err(HandoffError::RecoveryExhausted);
            }
            attempts + 1
        } else {
            0
        };
        let failure = state.claim_failure.take();
        if failure == Some(false) {
            return Err(HandoffError::Storage(JournalStoreError::Unavailable));
        }
        let journal = state.journals.entry(request.journal_id.clone()).or_default();
        let epoch = journal.cursor.epoch.successor()?;
        journal.cursor.epoch = epoch;
        let claim = if terminal {
            WorkerClaim::confirmed_terminal(request.clone(), epoch)
        } else {
            WorkerClaim::confirmed(request.clone(), epoch)
        };
        state
            .claim_generations
            .insert((request.journal_id.clone(), epoch), scope.generation);
        state.receipts.insert(receipt_key, (request.clone(), claim.clone()));
        if let Some(previous) = state.claims.insert(
            request.journal_id.clone(),
            StoredClaim {
                claim: claim.clone(),
                revoked: CancelToken::new(),
                recoveries: recoveries.min(recovery_limit),
                recovery_limit,
                settlement: None,
                terminal_repairs,
                halted: false,
                started: false,
            },
        ) {
            previous.revoked.cancel();
        }
        if let Some(target) = inherited_target {
            state
                .recovery_targets
                .insert((request.journal_id.clone(), epoch), (claim.clone(), target));
        }
        if failure == Some(true) {
            return Err(HandoffError::Storage(JournalStoreError::Unavailable));
        }
        Ok(claim)
    }

    fn check_admission(
        &self,
        state: &mut MemoryState,
        request: &WorkerAdmissionRequest,
        prefix_error: HandoffError,
    ) -> Result<(), HandoffError> {
        self.check_locked(state, &request.source)?;
        if !request.source.can_execute() {
            return Err(HandoffError::RecoveryExhausted);
        }
        if state
            .recovery_targets
            .contains_key(&(request.source.journal_id().clone(), request.source.epoch()))
        {
            return Err(HandoffError::RecoveryRequired);
        }
        if request.destination.journal_id != *request.source.journal_id()
            || request.destination.predecessor != Some(request.source.epoch())
            || request.destination.worker == *request.source.worker()
        {
            return Err(HandoffError::AdmissionConflict);
        }
        let journal = state
            .journals
            .get(request.source.journal_id())
            .ok_or(HandoffError::Fenced)?;
        if request.expected != journal.cursor || request.expected.epoch != request.source.epoch() {
            return Err(prefix_error);
        }
        let bytes = journal
            .events
            .iter()
            .try_fold(journal.snapshot.as_ref().map_or(0, Vec::len), |total, event| {
                total.checked_add(event.len())
            })
            .ok_or(JournalStoreError::TooLarge)?;
        if bytes > crate::journal::MAX_LOAD_BYTES || journal.events.len() > crate::journal::MAX_LOAD_EVENTS {
            return Err(JournalStoreError::TooLarge.into());
        }
        let prefix = JournalLoad {
            cursor: journal.cursor,
            snapshot: journal.snapshot.clone(),
            events: journal.events.clone(),
        };
        if worker_admission_fingerprint(&prefix) != request.prefix_fingerprint {
            return Err(HandoffError::AdmissionConflict);
        }
        if self.now(state)? >= request.destination.deadline {
            return Err(HandoffError::Deadline);
        }
        if state.receipts.contains_key(&(
            request.destination.journal_id.clone(),
            request.destination.worker.clone(),
        )) {
            return Err(HandoffError::AdmissionConflict);
        }
        Ok(())
    }

    fn now(&self, state: &mut MemoryState) -> Result<UnixMillis, HandoffError> {
        let now = UnixMillis::from_system_time(self.clock.now()).ok_or(HandoffError::Deadline)?;
        if state.last_clock.is_some_and(|previous| now < previous) {
            return Err(HandoffError::Deadline);
        }
        state.last_clock = Some(now);
        Ok(now)
    }

    fn check_access_locked(
        &self,
        state: &mut MemoryState,
        claim: &WorkerClaim,
        access: ClaimAccess,
    ) -> Result<(), HandoffError> {
        self.check_locked(state, claim)?;
        if access == ClaimAccess::Execution {
            if !claim.can_execute() {
                return Err(HandoffError::RecoveryExhausted);
            }
            if state
                .recovery_targets
                .contains_key(&(claim.journal_id().clone(), claim.epoch()))
            {
                return Err(HandoffError::RecoveryRequired);
            }
        }
        Ok(())
    }

    fn check_locked(&self, state: &mut MemoryState, claim: &WorkerClaim) -> Result<(), HandoffError> {
        let scope = state
            .scopes
            .get(claim.journal_id())
            .map_or_else(|| ScopeLedger::default().status(), ScopeLedger::status);
        if scope.disposition != ScopeDisposition::Active
            || state
                .claim_generations
                .get(&(claim.journal_id().clone(), claim.epoch()))
                != Some(&scope.generation)
        {
            return Err(HandoffError::Fenced);
        }
        let current = state.claims.get(claim.journal_id()).ok_or(HandoffError::Fenced)?;
        if current.halted {
            return Err(HandoffError::RecoveryExhausted);
        }
        if current.claim != *claim
            || current.settlement.is_some()
            || state
                .journals
                .get(claim.journal_id())
                .is_none_or(|journal| journal.cursor.epoch != claim.epoch())
        {
            return Err(HandoffError::Fenced);
        }
        let now = self.now(state)?;
        if now >= claim.deadline() {
            return Err(HandoffError::Deadline);
        }
        Ok(())
    }
}

fn append_locked(
    state: &mut MemoryState,
    id: &JournalId,
    expected: JournalCursor,
    event: &[u8],
) -> Result<JournalCursor, JournalStoreError> {
    let failure = state.append_failure.take();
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
    if failure == Some(false) {
        return Err(JournalStoreError::Unavailable);
    }
    let receipt = expected.successor()?;
    journal.events.push(event.to_vec());
    journal.last_append = Some((expected, event.to_vec()));
    journal.cursor = receipt;
    if failure == Some(true) {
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
        let mut state = self.state.lock().expect("journal store poisoned");
        let journal = state.journals.entry(id.clone()).or_default();
        let bytes = journal
            .events
            .iter()
            .try_fold(journal.snapshot.as_ref().map_or(0, Vec::len), |sum, event| {
                sum.checked_add(event.len())
            })
            .ok_or(JournalStoreError::TooLarge)?;
        if bytes > bounds.bytes() || journal.events.len() > bounds.events() {
            return Err(JournalStoreError::TooLarge);
        }
        Ok(JournalLoad {
            cursor: journal.cursor,
            snapshot: journal.snapshot.clone(),
            events: journal.events.clone(),
        })
    }

    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        let mut state = self.state.lock().expect("journal store poisoned");
        append_locked(&mut state, id, expected, event)
    }

    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        let mut state = self.state.lock().expect("journal store poisoned");
        checkpoint_locked(&mut state, id, expected, snapshot)
    }

    async fn put_blob(&self, id: &JournalId, digest: &ContentHash, bytes: &[u8]) -> Result<(), JournalStoreError> {
        let mut state = self.state.lock().expect("journal store poisoned");
        state.blobs.insert((id.clone(), *digest), bytes.to_vec());
        Ok(())
    }

    async fn get_blob(&self, id: &JournalId, digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        let state = self.state.lock().expect("journal store poisoned");
        Ok(state.blobs.get(&(id.clone(), *digest)).cloned())
    }

    async fn put_blob_at_epoch(
        &self,
        id: &JournalId,
        epoch: JournalEpoch,
        digest: &ContentHash,
        bytes: &[u8],
    ) -> Result<(), JournalStoreError> {
        let mut state = self.state.lock().expect("journal store poisoned");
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
        let mut state = self.state.lock().expect("journal store poisoned");
        if state.journals.entry(id.clone()).or_default().cursor.epoch != epoch {
            return Err(JournalStoreError::Fenced);
        }
        Ok(state.blobs.get(&(id.clone(), *digest)).cloned())
    }
}

#[async_trait]
impl HandoffStore for MemoryJournalStore {
    async fn scope_status(&self, journal: &JournalId) -> Result<ScopeStatus, HandoffError> {
        let state = self.state.lock().expect("journal store poisoned");
        Ok(state
            .scopes
            .get(journal)
            .map_or_else(|| ScopeLedger::default().status(), ScopeLedger::status))
    }

    async fn prepare_worker_admission(
        &self,
        request: WorkerAdmissionRequest,
    ) -> Result<WorkerAdmissionReceipt, HandoffError> {
        let mut state = self.state.lock().expect("journal store poisoned");
        let key = (request.source.journal_id().clone(), request.id.as_str().to_owned());
        if let Some(record) = state.admissions.get(&key) {
            let receipt = match record {
                WorkerAdmissionStatus::Prepared(receipt)
                | WorkerAdmissionStatus::Admitted { admission: receipt, .. } => receipt,
            };
            return if receipt.request() == &request {
                Ok(receipt.clone())
            } else {
                Err(HandoffError::AdmissionConflict)
            };
        }
        self.check_admission(&mut state, &request, HandoffError::Fenced)?;
        if state.admissions.values().any(|record| {
            let receipt = match record {
                WorkerAdmissionStatus::Prepared(receipt)
                | WorkerAdmissionStatus::Admitted { admission: receipt, .. } => receipt,
            };
            receipt.request().destination.journal_id == request.destination.journal_id
                && receipt.request().destination.worker == request.destination.worker
        }) {
            return Err(HandoffError::AdmissionConflict);
        }
        if state
            .admissions
            .keys()
            .filter(|(id, _)| id == request.source.journal_id())
            .count()
            >= MAX_WORKER_ADMISSIONS
        {
            return Err(JournalStoreError::TooLarge.into());
        }
        let receipt = WorkerAdmissionReceipt::confirmed(request);
        state
            .admissions
            .insert(key, WorkerAdmissionStatus::Prepared(receipt.clone()));
        Ok(receipt)
    }

    async fn admit_worker_admission(&self, admission: &WorkerAdmissionReceipt) -> Result<WorkerClaim, HandoffError> {
        let request = admission.request();
        let key = (request.source.journal_id().clone(), request.id.as_str().to_owned());
        let mut state = self.state.lock().expect("journal store poisoned");
        match state.admissions.get(&key) {
            Some(WorkerAdmissionStatus::Admitted {
                admission: previous,
                claim,
            }) if previous == admission => return Ok(claim.clone()),
            Some(WorkerAdmissionStatus::Prepared(previous)) if previous == admission => (),
            _ => return Err(HandoffError::AdmissionConflict),
        }
        self.check_admission(&mut state, request, HandoffError::AdmissionConflict)?;
        let failure = state.claim_failure.take();
        if failure == Some(false) {
            return Err(JournalStoreError::Unavailable.into());
        }
        let claim = self.claim_state(&mut state, request.destination.clone(), false, true)?;
        state.admissions.insert(
            key,
            WorkerAdmissionStatus::Admitted {
                admission: admission.clone(),
                claim: claim.clone(),
            },
        );
        if failure == Some(true) {
            return Err(JournalStoreError::Unavailable.into());
        }
        Ok(claim)
    }

    async fn worker_admission(
        &self,
        journal: &JournalId,
        id: &WorkerAdmissionId,
    ) -> Result<Option<WorkerAdmissionStatus>, HandoffError> {
        Ok(self
            .state
            .lock()
            .expect("journal store poisoned")
            .admissions
            .get(&(journal.clone(), id.as_str().to_owned()))
            .cloned())
    }

    async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.claim_locked(request, false)
    }

    async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.claim_locked(request, true)
    }

    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        let mut state = self.state.lock().expect("journal store poisoned");
        self.check_locked(&mut state, claim)?;
        if !claim.can_execute() {
            return Err(HandoffError::RecoveryExhausted);
        }
        if state
            .recovery_targets
            .contains_key(&(claim.journal_id().clone(), claim.epoch()))
        {
            return Err(HandoffError::RecoveryRequired);
        }
        let started = state
            .claims
            .get(claim.journal_id())
            .ok_or(HandoffError::Fenced)?
            .started;
        if started {
            return Err(HandoffError::AlreadyRunning);
        }
        let failure = state.start_failure.take();
        if failure == Some(false) {
            return Err(HandoffError::Storage(JournalStoreError::Unavailable));
        }
        state
            .claims
            .get_mut(claim.journal_id())
            .ok_or(HandoffError::Fenced)?
            .started = true;
        if failure == Some(true) {
            return Err(HandoffError::Storage(JournalStoreError::Unavailable));
        }
        Ok(())
    }

    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        let mut state = self.state.lock().expect("journal store poisoned");
        self.check_locked(&mut state, claim)?;
        if !claim.can_execute() {
            return Err(HandoffError::RecoveryExhausted);
        }
        if state
            .recovery_targets
            .contains_key(&(claim.journal_id().clone(), claim.epoch()))
        {
            return Err(HandoffError::RecoveryRequired);
        }
        Ok(())
    }

    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        let mut state = self.state.lock().expect("journal store poisoned");
        self.check_locked(&mut state, claim)
    }

    async fn confirm_claim(&self, claim: &WorkerClaim, access: ClaimAccess) -> Result<(), HandoffError> {
        let mut state = self
            .state
            .try_lock()
            .map_err(|_| HandoffError::Storage(JournalStoreError::Unavailable))?;
        self.check_access_locked(&mut state, claim, access)
    }

    async fn load_claimed(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
        bounds: LoadBounds,
    ) -> Result<JournalLoad, HandoffError> {
        let mut state = self
            .state
            .try_lock()
            .map_err(|_| HandoffError::Storage(JournalStoreError::Unavailable))?;
        self.check_access_locked(&mut state, claim, access)?;
        let journal = state.journals.get(claim.journal_id()).ok_or(HandoffError::Fenced)?;
        let bytes = journal
            .events
            .iter()
            .try_fold(journal.snapshot.as_ref().map_or(0, Vec::len), |total, event| {
                total.checked_add(event.len())
            })
            .ok_or(JournalStoreError::TooLarge)?;
        if bytes > bounds.bytes() || journal.events.len() > bounds.events() {
            return Err(JournalStoreError::TooLarge.into());
        }
        Ok(JournalLoad {
            cursor: journal.cursor,
            snapshot: journal.snapshot.clone(),
            events: journal.events.clone(),
        })
    }

    async fn revoked(&self, claim: &WorkerClaim) {
        let token = {
            let state = self.state.lock().expect("journal store poisoned");
            state
                .claims
                .get(claim.journal_id())
                .filter(|current| current.claim == *claim)
                .map(|current| current.revoked.clone())
        };
        if let Some(token) = token {
            token.cancelled().await;
        }
    }

    async fn recovery_target(
        &self,
        claim: &WorkerClaim,
        proposed: RecoveryTarget,
    ) -> Result<RecoveryTarget, HandoffError> {
        let mut state = self.state.lock().expect("journal store poisoned");
        let key = (claim.journal_id().clone(), claim.epoch());
        if let Some((receipt, target)) = state.recovery_targets.get(&key) {
            return if receipt == claim {
                Ok(target.clone())
            } else {
                Err(HandoffError::Fenced)
            };
        }
        self.check_locked(&mut state, claim)?;
        let failure = state.recovery_target_failure.take();
        state.recovery_targets.insert(key, (claim.clone(), proposed.clone()));
        if failure == Some(true) {
            return Err(HandoffError::Storage(JournalStoreError::Unavailable));
        }
        Ok(proposed)
    }

    async fn bound_recovery_target(&self, claim: &WorkerClaim) -> Result<Option<RecoveryTarget>, HandoffError> {
        let state = self.state.lock().expect("journal store poisoned");
        let key = (claim.journal_id().clone(), claim.epoch());
        if let Some((receipt, target)) = state.recovery_targets.get(&key) {
            return if receipt == claim {
                Ok(Some(target.clone()))
            } else {
                Err(HandoffError::Fenced)
            };
        }
        let receipt_key = (claim.journal_id().clone(), claim.worker().clone());
        if state
            .receipts
            .get(&receipt_key)
            .is_some_and(|(_, receipt)| receipt == claim)
        {
            Ok(None)
        } else {
            Err(HandoffError::Fenced)
        }
    }

    async fn settle(&self, claim: &WorkerClaim, outcome: Settlement) -> Result<(), HandoffError> {
        if !claim.can_execute() && outcome != Settlement::Failed {
            return Err(HandoffError::Invalid);
        }
        let mut state = self.state.lock().expect("journal store poisoned");
        let key = (claim.journal_id().clone(), claim.epoch());
        if let Some((receipt, previous)) = state.settlements.get(&key) {
            return if receipt == claim && *previous == outcome {
                Ok(())
            } else {
                Err(HandoffError::Invalid)
            };
        }
        if state.recovery_targets.contains_key(&key) && outcome != Settlement::Failed {
            return Err(HandoffError::Invalid);
        }
        let authority = self.check_locked(&mut state, claim);
        if authority != Ok(())
            && !(authority == Err(HandoffError::Deadline)
                && matches!(outcome, Settlement::Cutoff | Settlement::EngineStopped))
        {
            return authority;
        }
        if authority == Err(HandoffError::Deadline) && self.now(&mut state)? < claim.deadline() {
            return Err(HandoffError::Deadline);
        }
        let failure = state.settlement_failure.take();
        let current = state.claims.get_mut(claim.journal_id()).ok_or(HandoffError::Fenced)?;
        current.settlement = Some(outcome);
        current.revoked.cancel();
        state.settlements.insert(key, (claim.clone(), outcome));
        if failure == Some(true) {
            return Err(HandoffError::Storage(JournalStoreError::Unavailable));
        }
        Ok(())
    }

    async fn settlement(&self, claim: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        let state = self.state.lock().expect("journal store poisoned");
        Ok(state
            .settlements
            .get(&(claim.journal_id().clone(), claim.epoch()))
            .filter(|(receipt, _)| receipt == claim)
            .map(|(_, outcome)| *outcome))
    }

    async fn append_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        let mut state = self.state.lock().expect("journal store poisoned");
        self.check_locked(&mut state, claim)
            .map_err(|_| JournalStoreError::Fenced)?;
        if expected.epoch != claim.epoch() {
            return Err(JournalStoreError::Fenced);
        }
        append_locked(&mut state, claim.journal_id(), expected, event)
    }

    async fn checkpoint_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        let mut state = self.state.lock().expect("journal store poisoned");
        self.check_locked(&mut state, claim)
            .map_err(|_| JournalStoreError::Fenced)?;
        if expected.epoch != claim.epoch() {
            return Err(JournalStoreError::Fenced);
        }
        checkpoint_locked(&mut state, claim.journal_id(), expected, snapshot)
    }
}

#[async_trait]
impl ScopeAdminStore for MemoryJournalStore {
    async fn change_scope(
        &self,
        journal: &JournalId,
        change: ScopeChange,
    ) -> Result<ScopeChangeReceipt, ScopeAdminError> {
        let mut state = self.state.lock().expect("journal store poisoned");
        let ledger = state.scopes.entry(journal.clone()).or_default();
        let prior = ledger.status();
        let receipt = ledger.change(journal, change)?;
        if ledger.status() != prior
            && let Some(current) = state.claims.get(journal)
        {
            current.revoked.cancel();
        }
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::task::{Context, Poll};
    use std::time::{Duration, SystemTime};

    use futures_executor::block_on;
    use futures_util::task::noop_waker;

    use super::*;
    use crate::handoff::{RecoveryLimit, WorkerId};
    use crate::memory::FixedClock;

    fn request(worker: &str, predecessor: Option<JournalEpoch>) -> ClaimRequest {
        ClaimRequest {
            journal_id: JournalId::new("session").unwrap(),
            worker: WorkerId::new(worker).unwrap(),
            predecessor,
            deadline: UnixMillis::new(1_000),
            recovery_limit: RecoveryLimit::new(2).unwrap(),
        }
    }

    #[test]
    fn successor_atomically_fences_predecessor_writes_before_announcement() {
        block_on(async {
            let store = MemoryJournalStore::default();
            let first = store.claim(request("first", None)).await.unwrap();
            let before = store.load(first.journal_id(), LoadBounds::default()).await.unwrap();
            let successor = store.claim(request("second", Some(first.epoch()))).await.unwrap();
            assert_eq!(store.check(&first), Err(HandoffError::Fenced));
            assert_eq!(
                store.append_claimed(&first, before.cursor, b"stale").await,
                Err(JournalStoreError::Fenced)
            );
            assert_eq!(
                store.checkpoint_claimed(&first, before.cursor, b"stale").await,
                Err(JournalStoreError::Fenced)
            );
            assert_eq!(
                store.append(first.journal_id(), before.cursor, b"stale").await,
                Err(JournalStoreError::Fenced)
            );
            assert_eq!(store.check(&successor), Ok(()));
            assert!(
                store
                    .load(first.journal_id(), LoadBounds::default())
                    .await
                    .unwrap()
                    .events
                    .is_empty()
            );
        });
    }

    #[test]
    fn forged_claim_with_same_epoch_cannot_write_or_settle() {
        block_on(async {
            let store = MemoryJournalStore::default();
            let actual = store.claim(request("actual", None)).await.unwrap();
            let forged = WorkerClaim::confirmed(request("forged", None), actual.epoch());
            let cursor = store
                .load(actual.journal_id(), LoadBounds::default())
                .await
                .unwrap()
                .cursor;
            assert_eq!(store.check(&forged), Err(HandoffError::Fenced));
            assert_eq!(
                store.append_claimed(&forged, cursor, b"forged").await,
                Err(JournalStoreError::Fenced)
            );
            assert_eq!(
                store.settle(&forged, Settlement::Failed).await,
                Err(HandoffError::Fenced)
            );
            assert_eq!(store.settlement(&forged).await.unwrap(), None);
            assert_eq!(store.bound_recovery_target(&forged).await, Err(HandoffError::Fenced));
        });
    }

    #[test]
    fn deadline_boundary_fences_claimed_writes_but_admits_outage_input() {
        block_on(async {
            let clock = FixedClock::new();
            let store = MemoryJournalStore::with_clock(Arc::new(clock.clone()));
            let claim = store.claim(request("first", None)).await.unwrap();
            let cursor = store
                .load(claim.journal_id(), LoadBounds::default())
                .await
                .unwrap()
                .cursor;
            clock.advance(Duration::from_millis(1_000));
            assert_eq!(store.check(&claim), Err(HandoffError::Deadline));
            assert_eq!(
                store.append_claimed(&claim, cursor, b"late").await,
                Err(JournalStoreError::Fenced)
            );
            assert_eq!(
                store.checkpoint_claimed(&claim, cursor, b"late").await,
                Err(JournalStoreError::Fenced)
            );
            let admitted = store.append(claim.journal_id(), cursor, b"queued input").await.unwrap();
            let reopened = store
                .clone()
                .load(claim.journal_id(), LoadBounds::default())
                .await
                .unwrap();
            assert_eq!(reopened.cursor, admitted);
            assert_eq!(reopened.events, vec![b"queued input".to_vec()]);
            assert_eq!(
                store.settle(&claim, Settlement::Completed).await,
                Err(HandoffError::Deadline)
            );
            store.settle(&claim, Settlement::Cutoff).await.unwrap();
        });
    }

    #[test]
    fn uncertain_claim_ack_retries_the_original_epoch_without_authorizing_a_different_worker() {
        block_on(async {
            let store = MemoryJournalStore::default();
            let wanted = request("first", None);
            store.fail_next_claim_after_write();
            assert_eq!(
                store.claim(wanted.clone()).await,
                Err(HandoffError::Storage(JournalStoreError::Unavailable))
            );
            assert_eq!(store.claim(request("other", None)).await, Err(HandoffError::Fenced));
            let confirmed = store.claim(wanted.clone()).await.unwrap();
            assert_eq!(store.claim(wanted).await.unwrap(), confirmed);
            assert_eq!(confirmed.epoch().get(), 2);
            assert_eq!(store.check(&confirmed), Ok(()));
        });
    }

    #[test]
    fn claim_failure_before_write_preserves_the_predecessor() {
        block_on(async {
            let store = MemoryJournalStore::default();
            let first = store.claim(request("first", None)).await.unwrap();
            store.fail_next_claim();
            assert_eq!(
                store.claim(request("second", Some(first.epoch()))).await,
                Err(HandoffError::Storage(JournalStoreError::Unavailable))
            );
            assert_eq!(store.check(&first), Ok(()));
        });
    }

    #[test]
    fn successor_claim_wakes_a_waiter_without_waiting_for_deadline() {
        block_on(async {
            let store = MemoryJournalStore::default();
            let first = store.claim(request("first", None)).await.unwrap();
            let mut waiter = Box::pin(store.revoked(&first));
            let waker = noop_waker();
            let mut context = Context::from_waker(&waker);
            assert_eq!(waiter.as_mut().poll(&mut context), Poll::Pending);
            store.claim(request("second", Some(first.epoch()))).await.unwrap();
            assert_eq!(waiter.as_mut().poll(&mut context), Poll::Ready(()));
        });
    }

    #[test]
    fn interrupted_turn_budget_survives_queue_appends_checkpoint_and_larger_successor_limit() {
        block_on(async {
            let store = MemoryJournalStore::default();
            let mut initial = request("first", None);
            initial.recovery_limit = RecoveryLimit::new(1).unwrap();
            let first = store.claim(initial).await.unwrap();
            store.settle(&first, Settlement::Cutoff).await.unwrap();
            let cursor = store
                .load(first.journal_id(), LoadBounds::default())
                .await
                .unwrap()
                .cursor;
            let cursor = store
                .append(first.journal_id(), cursor, b"another queued input")
                .await
                .unwrap();
            store
                .checkpoint(first.journal_id(), cursor, b"unchanged open turn")
                .await
                .unwrap();
            let mut next = request("second", Some(first.epoch()));
            next.recovery_limit = RecoveryLimit::new(64).unwrap();
            let second = store.clone().claim(next).await.unwrap();
            store.settle(&second, Settlement::EngineStopped).await.unwrap();
            assert_eq!(
                store.claim(request("third", Some(second.epoch()))).await,
                Err(HandoffError::RecoveryExhausted)
            );
        });
    }

    #[test]
    fn completed_turn_resets_the_recovery_budget_for_the_next_turn() {
        block_on(async {
            let store = MemoryJournalStore::default();
            let mut initial = request("first", None);
            initial.recovery_limit = RecoveryLimit::new(1).unwrap();
            let first = store.claim(initial).await.unwrap();
            let second = store.claim(request("second", Some(first.epoch()))).await.unwrap();
            store.settle(&second, Settlement::Completed).await.unwrap();
            let third = store.claim(request("third", Some(second.epoch()))).await.unwrap();
            let fourth = store.claim(request("fourth", Some(third.epoch()))).await.unwrap();
            assert_eq!(store.check(&fourth), Ok(()));
        });
    }

    #[test]
    fn failed_settlement_ack_retry_reads_a_receipt_after_takeover_without_a_stream() {
        block_on(async {
            let store = MemoryJournalStore::default();
            let first = store.claim(request("first", None)).await.unwrap();
            store.fail_next_settlement_after_write();
            assert_eq!(
                store.settle(&first, Settlement::Failed).await,
                Err(HandoffError::Storage(JournalStoreError::Unavailable))
            );
            let successor = store.claim(request("second", Some(first.epoch()))).await.unwrap();
            assert_eq!(
                store.clone().settlement(&first).await.unwrap(),
                Some(Settlement::Failed)
            );
            assert_eq!(store.settle(&first, Settlement::Failed).await, Ok(()));
            assert_eq!(
                store.settle(&first, Settlement::Completed).await,
                Err(HandoffError::Invalid)
            );
            assert_eq!(store.settlement(&successor).await.unwrap(), None);
            assert_eq!(store.check(&successor), Ok(()));
        });
    }

    #[test]
    fn exhausted_terminal_claim_cannot_execute_and_failure_cleanup_allows_later_work() {
        block_on(async {
            let store = MemoryJournalStore::default();
            assert_eq!(
                store.claim_terminal(request("early", None)).await,
                Err(HandoffError::Invalid)
            );
            let mut initial = request("first", None);
            initial.recovery_limit = RecoveryLimit::new(1).unwrap();
            let first = store.claim(initial).await.unwrap();
            store.settle(&first, Settlement::Cutoff).await.unwrap();
            let second = store.claim(request("second", Some(first.epoch()))).await.unwrap();
            store.settle(&second, Settlement::EngineStopped).await.unwrap();
            let exhausted = request("terminal", Some(second.epoch()));
            assert_eq!(
                store.claim(exhausted.clone()).await,
                Err(HandoffError::RecoveryExhausted)
            );
            let terminal = store.claim_terminal(exhausted.clone()).await.unwrap();
            assert!(!terminal.can_execute());
            assert_eq!(store.check(&terminal), Err(HandoffError::RecoveryExhausted));
            assert_eq!(store.check_journal(&terminal), Ok(()));
            assert_eq!(store.claim_terminal(exhausted).await.unwrap(), terminal);
            let forged_execution = WorkerClaim::confirmed(request("terminal", Some(second.epoch())), terminal.epoch());
            assert_eq!(store.check(&forged_execution), Err(HandoffError::Fenced));
            let cursor = store
                .load(terminal.journal_id(), LoadBounds::default())
                .await
                .unwrap()
                .cursor;
            store
                .append_claimed(&terminal, cursor, b"native terminal repair")
                .await
                .unwrap();
            assert_eq!(
                store.settle(&terminal, Settlement::Completed).await,
                Err(HandoffError::Invalid)
            );
            store.settle(&terminal, Settlement::Failed).await.unwrap();
            let next = store.claim(request("next turn", Some(terminal.epoch()))).await.unwrap();
            assert!(next.can_execute());
            assert_eq!(store.check(&next), Ok(()));
            assert_eq!(store.settlement(&terminal).await.unwrap(), Some(Settlement::Failed));
        });
    }

    #[test]
    fn repeated_terminal_repair_crashes_durably_halt_authority_and_retain_queued_input() {
        block_on(async {
            let store = MemoryJournalStore::default();
            let mut initial = request("first", None);
            initial.recovery_limit = RecoveryLimit::new(1).unwrap();
            let first = store.claim(initial).await.unwrap();
            let second = store.claim(request("second", Some(first.epoch()))).await.unwrap();
            let terminal = store
                .claim_terminal(request("repair one", Some(second.epoch())))
                .await
                .unwrap();
            let terminal = store
                .clone()
                .claim_terminal(request("repair two", Some(terminal.epoch())))
                .await
                .unwrap();
            assert!(!terminal.can_execute());
            let before = store
                .load(terminal.journal_id(), LoadBounds::default())
                .await
                .unwrap()
                .cursor;
            assert_eq!(
                store
                    .claim_terminal(request("repair three", Some(terminal.epoch())))
                    .await,
                Err(HandoffError::RecoveryExhausted)
            );
            assert_eq!(store.check_journal(&terminal), Err(HandoffError::RecoveryExhausted));
            assert_eq!(
                store.append_claimed(&terminal, before, b"stale repair").await,
                Err(JournalStoreError::Fenced)
            );
            let reopened = store.clone();
            assert_eq!(
                reopened.claim(request("new worker", Some(terminal.epoch()))).await,
                Err(HandoffError::RecoveryExhausted)
            );
            assert_eq!(
                reopened
                    .claim_terminal(request("new repair", Some(terminal.epoch())))
                    .await,
                Err(HandoffError::RecoveryExhausted)
            );
            let after = reopened
                .load(terminal.journal_id(), LoadBounds::default())
                .await
                .unwrap()
                .cursor;
            assert!(after.epoch.get() > before.epoch.get());
            reopened
                .append(terminal.journal_id(), after, b"queued during halt")
                .await
                .unwrap();
            assert_eq!(
                store
                    .load(terminal.journal_id(), LoadBounds::default())
                    .await
                    .unwrap()
                    .events,
                vec![b"queued during halt".to_vec()]
            );
        });
    }

    #[test]
    fn expired_superseded_failure_retry_returns_original_receipt_without_new_authority() {
        block_on(async {
            let clock = FixedClock::new();
            let store = MemoryJournalStore::with_clock(Arc::new(clock.clone()));
            let original = request("first", None);
            let first = store.claim(original.clone()).await.unwrap();
            store.settle(&first, Settlement::Failed).await.unwrap();
            clock.advance(Duration::from_millis(1_000));
            let mut successor = request("second", Some(first.epoch()));
            successor.deadline = UnixMillis::new(2_000);
            let second = store.claim(successor).await.unwrap();
            let recovered = store.claim(original).await.unwrap();
            assert_eq!(recovered, first);
            assert_eq!(store.settlement(&recovered).await.unwrap(), Some(Settlement::Failed));
            assert_eq!(store.check(&recovered), Err(HandoffError::Fenced));
            assert_eq!(store.check(&second), Ok(()));
        });
    }

    #[test]
    fn exact_claim_retry_cannot_start_a_second_execution_in_the_same_epoch() {
        block_on(async {
            let store = MemoryJournalStore::default();
            let request = request("first", None);
            let first = store.claim(request.clone()).await.unwrap();
            store.start(&first).await.unwrap();
            let retry = store.clone().claim(request).await.unwrap();
            assert_eq!(retry, first);
            assert_eq!(store.start(&retry).await, Err(HandoffError::AlreadyRunning));
        });
    }

    #[test]
    fn uncertain_start_ack_forbids_execution_retry_until_a_successor_claims() {
        block_on(async {
            let store = MemoryJournalStore::default();
            let first = store.claim(request("first", None)).await.unwrap();
            store.fail_next_start();
            assert_eq!(
                store.start(&first).await,
                Err(HandoffError::Storage(JournalStoreError::Unavailable))
            );
            store.fail_next_start_after_write();
            assert_eq!(
                store.start(&first).await,
                Err(HandoffError::Storage(JournalStoreError::Unavailable))
            );
            assert_eq!(store.clone().start(&first).await, Err(HandoffError::AlreadyRunning));
            let successor = store.claim(request("second", Some(first.epoch()))).await.unwrap();
            assert_eq!(store.start(&first).await, Err(HandoffError::Fenced));
            store.start(&successor).await.unwrap();
        });
    }

    #[test]
    fn repair_target_ack_loss_cannot_redirect_cleanup_to_the_next_input_after_takeover() {
        block_on(async {
            let store = MemoryJournalStore::default();
            let first = store.claim(request("first", None)).await.unwrap();
            let original = RecoveryTarget {
                turn_id: NonZeroU64::MIN,
                input: Some(JournalId::new("original input").unwrap()),
            };
            let proposed_next = RecoveryTarget {
                turn_id: NonZeroU64::new(2).unwrap(),
                input: Some(JournalId::new("next input").unwrap()),
            };
            assert_eq!(store.bound_recovery_target(&first).await.unwrap(), None);
            store.fail_next_recovery_target_after_write();
            assert_eq!(
                store.recovery_target(&first, original.clone()).await,
                Err(HandoffError::Storage(JournalStoreError::Unavailable))
            );
            assert_eq!(
                store
                    .clone()
                    .recovery_target(&first, proposed_next.clone())
                    .await
                    .unwrap(),
                original
            );
            store.settle(&first, Settlement::Failed).await.unwrap();
            let successor = store.claim(request("second", Some(first.epoch()))).await.unwrap();
            assert_eq!(
                store.recovery_target(&first, proposed_next.clone()).await.unwrap(),
                original
            );
            assert_eq!(
                store.bound_recovery_target(&first).await.unwrap(),
                Some(original.clone())
            );
            assert_eq!(store.bound_recovery_target(&successor).await.unwrap(), None);
            assert_eq!(
                store.recovery_target(&successor, proposed_next.clone()).await.unwrap(),
                proposed_next
            );
        });
    }

    #[test]
    fn successor_inherits_unsettled_repair_target_without_retargeting_the_next_prompt() {
        block_on(async {
            let store = MemoryJournalStore::default();
            let first = store.claim(request("first", None)).await.unwrap();
            let original = RecoveryTarget {
                turn_id: NonZeroU64::MIN,
                input: Some(JournalId::new("original input").unwrap()),
            };
            let proposed_next = RecoveryTarget {
                turn_id: NonZeroU64::new(2).unwrap(),
                input: Some(JournalId::new("next input").unwrap()),
            };
            store.recovery_target(&first, original.clone()).await.unwrap();
            let successor = store.claim(request("second", Some(first.epoch()))).await.unwrap();
            assert_eq!(
                store.bound_recovery_target(&successor).await.unwrap(),
                Some(original.clone())
            );
            assert_eq!(store.check(&successor), Err(HandoffError::RecoveryRequired));
            assert_eq!(store.start(&successor).await, Err(HandoffError::RecoveryRequired));
            assert_eq!(store.check_journal(&successor), Ok(()));
            assert_eq!(
                store.recovery_target(&successor, proposed_next).await.unwrap(),
                original
            );
            assert_eq!(
                store.settle(&successor, Settlement::Completed).await,
                Err(HandoffError::Invalid)
            );
            store.settle(&successor, Settlement::Failed).await.unwrap();
            let next_turn = store.claim(request("third", Some(successor.epoch()))).await.unwrap();
            assert_eq!(store.bound_recovery_target(&next_turn).await.unwrap(), None);
        });
    }

    #[test]
    fn clock_rollback_cannot_restore_expired_authority() {
        #[derive(Default)]
        struct ReversibleClock(Mutex<Duration>);
        impl Clock for ReversibleClock {
            fn now(&self) -> SystemTime {
                SystemTime::UNIX_EPOCH + *self.0.lock().unwrap()
            }
            fn elapsed(&self) -> Duration {
                *self.0.lock().unwrap()
            }
        }
        block_on(async {
            let clock = Arc::new(ReversibleClock::default());
            let store = MemoryJournalStore::with_clock(clock.clone());
            let first = store.claim(request("first", None)).await.unwrap();
            *clock.0.lock().unwrap() = Duration::from_millis(1_000);
            assert_eq!(store.check(&first), Err(HandoffError::Deadline));
            *clock.0.lock().unwrap() = Duration::from_millis(100);
            assert_eq!(store.check(&first), Err(HandoffError::Deadline));
            assert_eq!(
                store.settle(&first, Settlement::Cutoff).await,
                Err(HandoffError::Deadline)
            );
            assert_eq!(
                store.claim(request("second", Some(first.epoch()))).await,
                Err(HandoffError::Deadline)
            );
        });
    }
}
