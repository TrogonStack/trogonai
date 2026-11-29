//! Durable journal and worker receipts through admitted private storage.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::FutureExt;
use serde::{Deserialize, Deserializer, Serialize};
use trogonai_harness_host::handoff::{
    ClaimAccess, ClaimRequest, HandoffError, HandoffStore, MAX_TERMINAL_REPAIRS, MAX_WORKER_ADMISSIONS, RecoveryLimit,
    RecoveryTarget, Settlement, WorkerAdmissionId, WorkerAdmissionMetadata, WorkerAdmissionReceipt,
    WorkerAdmissionRequest, WorkerAdmissionStatus, WorkerClaim, WorkerId, worker_admission_fingerprint,
};
use trogonai_harness_host::journal::{
    JournalCursor, JournalEpoch, JournalId, JournalLoad, JournalSequence, JournalStore, JournalStoreError, LoadBounds,
    MAX_LOAD_BYTES, MAX_LOAD_EVENTS,
};
use trogonai_harness_host::private_state::{HostFailureError, LeafName, PrivateFileLock, PrivateStore};
use trogonai_harness_host::scope_lifecycle::{
    ScopeAdminError, ScopeChange, ScopeChangeReceipt, ScopeDisposition, ScopeGeneration, ScopeLedger, ScopeStatus,
};
use trogonai_harness_host::{CancelToken, Clock, Timer};
use trogonai_harness_types::{ContentHash, UnixMillis};

mod constants;
use constants::MAX_RECEIPTS;

/// Limits on retained journal state and advisory lock acquisition.
#[derive(Debug, Clone, Copy)]
pub struct DurableJournalLimits {
    max_state_bytes: usize,
    lock_timeout: Duration,
}

impl DurableJournalLimits {
    /// Validates a finite state budget and positive lock wait.
    pub fn new(max_state_bytes: usize, lock_timeout: Duration) -> Result<Self, JournalStoreError> {
        if max_state_bytes == 0
            || max_state_bytes > 32 * 1024 * 1024
            || lock_timeout.is_zero()
            || lock_timeout > Duration::from_secs(60)
        {
            return Err(JournalStoreError::Invalid);
        }
        Ok(Self {
            max_state_bytes,
            lock_timeout,
        })
    }

    /// Maximum encoded state retained in one journal namespace.
    #[must_use]
    pub const fn max_state_bytes(self) -> usize {
        self.max_state_bytes
    }

    /// Maximum time spent acquiring a journal's stable lock.
    #[must_use]
    pub const fn lock_timeout(self) -> Duration {
        self.lock_timeout
    }
}

impl Default for DurableJournalLimits {
    fn default() -> Self {
        Self {
            max_state_bytes: 32 * 1024 * 1024,
            lock_timeout: Duration::from_secs(5),
        }
    }
}

/// Opaque journal storage rooted in an already admitted private directory.
///
/// Synchronous authority checks poll native storage once without waiting for a
/// lock. A capability that suspends is refused instead of nesting an executor.
pub struct DurableJournalStore {
    root: PrivateStore,
    clock: Arc<dyn Clock>,
    timer: Arc<dyn Timer>,
    cancel: CancelToken,
    limits: DurableJournalLimits,
}

impl DurableJournalStore {
    /// Retains only host-issued storage, time, cancellation and capacity capabilities.
    pub fn new(
        root: PrivateStore,
        clock: Arc<dyn Clock>,
        timer: Arc<dyn Timer>,
        cancel: CancelToken,
        limits: DurableJournalLimits,
    ) -> Result<Self, JournalStoreError> {
        Ok(Self {
            root,
            clock,
            timer,
            cancel,
            limits,
        })
    }

    fn leaf(id: &JournalId, extension: &str) -> LeafName {
        LeafName::new(format!(
            "journal-{}.{extension}",
            ContentHash::of(id.as_str().as_bytes())
        ))
        .expect("digest and fixed extension name one directory entry")
    }

    async fn read(&self, id: &JournalId, wait: Duration) -> Result<(PrivateFileLock, State), JournalStoreError> {
        if self.cancel.is_cancelled() {
            return Err(JournalStoreError::Unavailable);
        }
        let root = self.root.handle().stat().await.map_err(storage_error)?;
        if !root.is_private_dir() || root.owner.is_none() {
            return Err(JournalStoreError::Unavailable);
        }
        let guard = self
            .root
            .lock(
                &Self::leaf(id, "lock"),
                wait,
                self.clock.as_ref(),
                self.timer.as_ref(),
                &self.cancel,
            )
            .await
            .map_err(|_| JournalStoreError::Unavailable)?;
        let state = match self
            .root
            .handle()
            .open_child_file(&Self::leaf(id, "json"))
            .await
            .map_err(storage_error)?
        {
            Some(file) => {
                let stat = file.stat().await.map_err(storage_error)?;
                if !stat.is_private_file() || stat.owner != root.owner {
                    return Err(JournalStoreError::Unavailable);
                }
                let bytes = file
                    .read_all(self.limits.max_state_bytes)
                    .await
                    .map_err(storage_error)?;
                let state: State = serde_json::from_slice(&bytes).map_err(|_| JournalStoreError::Invalid)?;
                state.validate(id)?;
                state
            }
            None => State::empty(id.clone()),
        };
        Ok((guard, state))
    }

    async fn write(&self, state: &State) -> Result<(), JournalStoreError> {
        state.validate(&state.id)?;
        let bytes = serde_json::to_vec(state).map_err(|_| JournalStoreError::Invalid)?;
        if bytes.len() > self.limits.max_state_bytes {
            return Err(JournalStoreError::TooLarge);
        }
        self.root
            .replace(&Self::leaf(&state.id, "json"), &bytes)
            .await
            .map_err(|_| JournalStoreError::Unavailable)
    }

    async fn confirm(&self) -> Result<(), JournalStoreError> {
        self.root.sync().await.map_err(|_| JournalStoreError::Unavailable)
    }

    fn now(&self, state: &mut State) -> Result<UnixMillis, HandoffError> {
        let now = UnixMillis::from_system_time(self.clock.now()).ok_or(HandoffError::Deadline)?;
        if state.last_clock.is_some_and(|previous| now.as_millis() < previous) {
            return Err(HandoffError::Deadline);
        }
        state.last_clock = Some(now.as_millis());
        Ok(now)
    }

    fn owns(state: &State, claim: &WorkerClaim) -> Result<(), HandoffError> {
        let scope = state.scope_status();
        if scope.disposition != ScopeDisposition::Active {
            return Err(HandoffError::Fenced);
        }
        if state.halted {
            return Err(HandoffError::RecoveryExhausted);
        }
        let current = state.claims.last().ok_or(HandoffError::Fenced)?;
        if current.scope_generation.0.unwrap_or(ScopeGeneration::initial()) != scope.generation {
            return Err(HandoffError::Fenced);
        }
        if current.claim(&state.id)? != *claim || current.outcome.is_some() || state.epoch != claim.epoch() {
            return Err(HandoffError::Fenced);
        }
        Ok(())
    }

    async fn authority(&self, state: &mut State, claim: &WorkerClaim) -> Result<(), HandoffError> {
        Self::owns(state, claim)?;
        if self.now(state)? >= claim.deadline() {
            self.write(state).await?;
            return Err(HandoffError::Deadline);
        }
        Ok(())
    }

    async fn check_admission(
        &self,
        state: &mut State,
        request: &WorkerAdmissionRequest,
        prefix_error: HandoffError,
    ) -> Result<(), HandoffError> {
        Self::owns(state, &request.source)?;
        if !request.source.can_execute() {
            return Err(HandoffError::RecoveryExhausted);
        }
        if state.claims.last().is_some_and(|claim| claim.target.is_some()) {
            return Err(HandoffError::RecoveryRequired);
        }
        if request.destination.journal_id != state.id
            || request.destination.predecessor != Some(request.source.epoch())
            || request.destination.worker == *request.source.worker()
        {
            return Err(HandoffError::AdmissionConflict);
        }
        if request.expected != state.cursor() || request.expected.epoch != request.source.epoch() {
            return Err(prefix_error);
        }
        let prefix = JournalLoad {
            cursor: state.cursor(),
            snapshot: state.snapshot.clone(),
            events: state.events.clone(),
        };
        if worker_admission_fingerprint(&prefix) != request.prefix_fingerprint {
            return Err(HandoffError::AdmissionConflict);
        }
        if state
            .claims
            .iter()
            .any(|claim| claim.request.worker == request.destination.worker.as_str())
        {
            return Err(HandoffError::AdmissionConflict);
        }
        let now = self.now(state)?;
        if now >= request.source.deadline() || now >= request.destination.deadline {
            self.write(state).await?;
            return Err(HandoffError::Deadline);
        }
        Ok(())
    }

    async fn claim_record(&self, request: ClaimRequest, terminal: bool) -> Result<WorkerClaim, HandoffError> {
        let (_guard, mut state) = self.read(&request.journal_id, self.limits.lock_timeout).await?;
        let retry = state
            .claims
            .iter()
            .any(|receipt| receipt.request.worker == request.worker.as_str());
        let claim = self.claim_in(&mut state, request, terminal, false).await?;
        if retry {
            self.confirm().await?;
        } else {
            self.write(&state).await?;
        }
        Ok(claim)
    }

    async fn claim_in(
        &self,
        state: &mut State,
        request: ClaimRequest,
        terminal: bool,
        admission: bool,
    ) -> Result<WorkerClaim, HandoffError> {
        let scope = state.scope_status();
        if scope.disposition != ScopeDisposition::Active {
            return Err(HandoffError::Fenced);
        }
        if let Some(receipt) = state
            .claims
            .iter()
            .find(|receipt| receipt.request.worker == request.worker.as_str())
        {
            if receipt.request.request(&state.id)? != request {
                return Err(HandoffError::Invalid);
            }
            if receipt.execution == terminal {
                return Err(if terminal {
                    HandoffError::Invalid
                } else {
                    HandoffError::RecoveryExhausted
                });
            }
            if receipt.scope_generation.0.unwrap_or(ScopeGeneration::initial()) != scope.generation {
                return Err(HandoffError::Fenced);
            }
            let claim = receipt.claim(&state.id)?;
            return Ok(claim);
        }
        if !admission
            && state
                .admissions
                .records()
                .iter()
                .any(|record| record.admitted.is_none() && record.destination.worker == request.worker.as_str())
        {
            return Err(HandoffError::AdmissionRequired);
        }
        if self.now(state)? >= request.deadline {
            self.write(state).await?;
            return Err(HandoffError::Invalid);
        }
        if state.halted {
            return Err(HandoffError::RecoveryExhausted);
        }
        let previous = state.claims.last();
        if previous.map(|receipt| receipt.epoch) != request.predecessor
            || previous.is_some_and(|receipt| receipt.epoch != state.epoch)
        {
            return Err(HandoffError::Fenced);
        }
        let unresolved =
            previous.is_some_and(|receipt| !matches!(receipt.outcome, Some(Outcome::Completed | Outcome::Failed)));
        let (recoveries, recovery_limit) = if unresolved {
            (
                state.recoveries.checked_add(1).ok_or(HandoffError::RecoveryExhausted)?,
                state.recovery_limit.min(request.recovery_limit.get()),
            )
        } else {
            (0, request.recovery_limit.get())
        };
        if terminal && recoveries <= recovery_limit {
            return Err(HandoffError::Invalid);
        }
        if !terminal && recoveries > recovery_limit {
            return Err(HandoffError::RecoveryExhausted);
        }
        if terminal && state.terminal_repairs >= MAX_TERMINAL_REPAIRS {
            state.epoch = state.epoch.successor()?;
            state.last_append = None;
            state.halted = true;
            self.write(state).await?;
            return Err(HandoffError::RecoveryExhausted);
        }
        if state.claims.len() >= MAX_RECEIPTS {
            return Err(JournalStoreError::TooLarge.into());
        }
        let target = previous
            .filter(|_| unresolved)
            .and_then(|receipt| receipt.target.clone());
        let epoch = state.epoch.successor()?;
        let receipt = ClaimReceipt {
            scope_generation: ClaimGeneration(state.scope.0.as_ref().map(|_| scope.generation)),
            request: Request::from(&request),
            epoch,
            execution: !terminal,
            started: false,
            outcome: None,
            target,
        };
        let claim = receipt.claim(&state.id)?;
        state.epoch = epoch;
        state.last_append = None;
        state.recoveries = recoveries.min(recovery_limit);
        state.recovery_limit = recovery_limit;
        state.terminal_repairs = if terminal { state.terminal_repairs + 1 } else { 0 };
        state.claims.push(receipt);
        Ok(claim)
    }

    pub(crate) async fn change_scope_policy(
        &self,
        journal: &JournalId,
        change: ScopeChange,
    ) -> Result<ScopeChangeReceipt, ScopeAdminError> {
        let (_guard, mut state) = self.read(journal, self.limits.lock_timeout).await?;
        let mut ledger = state.scope.0.clone().unwrap_or_default();
        let prior = ledger.status();
        let receipt = ledger.change(journal, change)?;
        if ledger.status() == prior {
            self.confirm().await?;
            return Ok(receipt);
        }
        state.scope.0 = Some(ledger);
        state.version = 3;
        state.admissions.0.get_or_insert_with(Vec::new);
        for claim in &mut state.claims {
            claim.scope_generation.0.get_or_insert(ScopeGeneration::initial());
        }
        self.write(&state).await?;
        Ok(receipt)
    }

    async fn persist_authority_clock(
        &self,
        state: &State,
        previous_clock: Option<i64>,
    ) -> Result<(), JournalStoreError> {
        if state.last_clock == previous_clock {
            self.confirm().await
        } else {
            self.write(state).await
        }
    }

    async fn confirmed_claim_state(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
        bounds: Option<LoadBounds>,
    ) -> Result<(PrivateFileLock, State), HandoffError> {
        let sampled_clock = UnixMillis::from_system_time(self.clock.now()).ok_or(HandoffError::Deadline)?;
        let remaining = Duration::from_millis(
            u64::try_from(claim.deadline().as_millis().saturating_sub(sampled_clock.as_millis())).unwrap_or(0),
        );
        let wait = self.limits.lock_timeout.min(remaining);
        let (guard, mut state) = self.read(claim.journal_id(), wait).await?;
        if self.cancel.is_cancelled() {
            return Err(JournalStoreError::Unavailable.into());
        }
        Self::owns(&state, claim)?;
        let previous_clock = state.last_clock;
        // The pre-lock sample is this operation's own floor. A higher durable
        // clock written by another handle while this one waited is not a
        // rollback; only a live clock behind that floor is.
        state.last_clock = Some(
            previous_clock
                .unwrap_or(sampled_clock.as_millis())
                .max(sampled_clock.as_millis()),
        );
        if !self.now(&mut state).is_ok_and(|now| now < claim.deadline()) {
            self.persist_authority_clock(&state, previous_clock).await?;
            return Err(HandoffError::Deadline);
        }
        if access == ClaimAccess::Execution {
            if !claim.can_execute() {
                return Err(HandoffError::RecoveryExhausted);
            }
            if state.claims.last().is_some_and(|receipt| receipt.target.is_some()) {
                return Err(HandoffError::RecoveryRequired);
            }
        }
        if let Some(bounds) = bounds
            && (state.payload_bytes()? > bounds.bytes() || state.events.len() > bounds.events())
        {
            return Err(JournalStoreError::TooLarge.into());
        }
        self.persist_authority_clock(&state, previous_clock).await?;
        if self.cancel.is_cancelled() {
            return Err(JournalStoreError::Unavailable.into());
        }
        Ok((guard, state))
    }

    async fn check_current(&self, claim: &WorkerClaim, execution: bool) -> Result<(), HandoffError> {
        let (_guard, mut state) = self.read(claim.journal_id(), Duration::ZERO).await?;
        self.authority(&mut state, claim).await?;
        if execution {
            if !claim.can_execute() {
                return Err(HandoffError::RecoveryExhausted);
            }
            if state.claims.last().is_some_and(|receipt| receipt.target.is_some()) {
                return Err(HandoffError::RecoveryRequired);
            }
        }
        self.write(&state).await?;
        Ok(())
    }
}

fn storage_error(error: HostFailureError) -> JournalStoreError {
    match error {
        HostFailureError::TooLarge => JournalStoreError::TooLarge,
        _ => JournalStoreError::Unavailable,
    }
}

#[derive(Default, Serialize)]
#[serde(transparent)]
struct AdmissionRecords(Option<Vec<StoredAdmission>>);

impl<'de> Deserialize<'de> for AdmissionRecords {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::<StoredAdmission>::deserialize(deserializer).map(|records| Self(Some(records)))
    }
}

impl AdmissionRecords {
    fn is_absent(&self) -> bool {
        self.0.is_none()
    }

    fn records(&self) -> &[StoredAdmission] {
        self.0.as_deref().unwrap_or_default()
    }
}

#[derive(Default, Serialize)]
#[serde(transparent)]
struct ScopeRecords(Option<ScopeLedger>);

impl<'de> Deserialize<'de> for ScopeRecords {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        ScopeLedger::deserialize(deserializer).map(|ledger| Self(Some(ledger)))
    }
}

impl ScopeRecords {
    fn is_absent(&self) -> bool {
        self.0.is_none()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredAdmission {
    id: String,
    source: Request,
    source_epoch: JournalEpoch,
    expected_epoch: JournalEpoch,
    expected_sequence: JournalSequence,
    prefix_fingerprint: ContentHash,
    destination: Request,
    metadata: Vec<u8>,
    admitted: Option<JournalEpoch>,
}

impl StoredAdmission {
    fn receipt(&self, journal: &JournalId) -> Result<WorkerAdmissionReceipt, HandoffError> {
        Ok(WorkerAdmissionReceipt::confirmed(WorkerAdmissionRequest {
            id: WorkerAdmissionId::new(self.id.clone())?,
            source: WorkerClaim::confirmed(self.source.request(journal)?, self.source_epoch),
            expected: JournalCursor {
                epoch: self.expected_epoch,
                sequence: self.expected_sequence,
            },
            prefix_fingerprint: self.prefix_fingerprint,
            destination: self.destination.request(journal)?,
            metadata: WorkerAdmissionMetadata::new(self.metadata.clone())?,
        }))
    }

    fn status(&self, journal: &JournalId) -> Result<WorkerAdmissionStatus, HandoffError> {
        let receipt = self.receipt(journal)?;
        Ok(match self.admitted {
            Some(epoch) => WorkerAdmissionStatus::Admitted {
                claim: WorkerClaim::confirmed(receipt.request().destination.clone(), epoch),
                admission: receipt,
            },
            None => WorkerAdmissionStatus::Prepared(receipt),
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    version: u32,
    id: JournalId,
    epoch: JournalEpoch,
    sequence: JournalSequence,
    snapshot: Option<Vec<u8>>,
    events: Vec<Vec<u8>>,
    last_append: Option<AppendReceipt>,
    claims: Vec<ClaimReceipt>,
    recoveries: usize,
    recovery_limit: usize,
    terminal_repairs: usize,
    halted: bool,
    last_clock: Option<i64>,
    blobs: BTreeMap<String, Vec<u8>>,
    #[serde(default, skip_serializing_if = "AdmissionRecords::is_absent")]
    admissions: AdmissionRecords,
    #[serde(default, skip_serializing_if = "ScopeRecords::is_absent")]
    scope: ScopeRecords,
}

impl State {
    fn empty(id: JournalId) -> Self {
        Self {
            version: 1,
            id,
            epoch: JournalEpoch::new(NonZeroU64::MIN),
            sequence: JournalSequence::default(),
            snapshot: None,
            events: Vec::new(),
            last_append: None,
            claims: Vec::new(),
            recoveries: 0,
            recovery_limit: 0,
            terminal_repairs: 0,
            halted: false,
            last_clock: None,
            blobs: BTreeMap::new(),
            admissions: AdmissionRecords::default(),
            scope: ScopeRecords::default(),
        }
    }

    fn scope_status(&self) -> ScopeStatus {
        self.scope
            .0
            .as_ref()
            .map_or_else(|| ScopeLedger::default().status(), ScopeLedger::status)
    }

    fn cursor(&self) -> JournalCursor {
        JournalCursor {
            epoch: self.epoch,
            sequence: self.sequence,
        }
    }

    fn payload_bytes(&self) -> Result<usize, JournalStoreError> {
        self.events
            .iter()
            .try_fold(self.snapshot.as_ref().map_or(0, Vec::len), |total, event| {
                total.checked_add(event.len()).ok_or(JournalStoreError::TooLarge)
            })
    }

    fn validate(&self, id: &JournalId) -> Result<(), JournalStoreError> {
        if !matches!(
            (self.version, &self.admissions.0, &self.scope.0),
            (1, None, None) | (2, Some(_), None) | (3, Some(_), Some(_))
        ) || self.id != *id
            || self.sequence.get() < self.events.len() as u64
            || (self.snapshot.is_none() && self.sequence.get() != self.events.len() as u64)
            || self.claims.len() > MAX_RECEIPTS
            || self.terminal_repairs > MAX_TERMINAL_REPAIRS
            || self.recoveries > self.recovery_limit
            || self.recovery_limit > trogonai_harness_host::handoff::MAX_RECOVERY_CLAIMS
        {
            return Err(JournalStoreError::Invalid);
        }
        if let Some(scope) = &self.scope.0 {
            scope.validate_journal(id).map_err(|_| JournalStoreError::Invalid)?;
            if scope.is_empty() {
                return Err(JournalStoreError::Invalid);
            }
        }
        if self.events.len() > MAX_LOAD_EVENTS || self.payload_bytes()? > MAX_LOAD_BYTES {
            return Err(JournalStoreError::TooLarge);
        }
        if let Some(receipt) = &self.last_append
            && (receipt.epoch != self.epoch || receipt.sequence.successor()? != self.sequence)
        {
            return Err(JournalStoreError::Invalid);
        }
        let mut workers = BTreeSet::new();
        let mut previous = None;
        let mut previous_generation = ScopeGeneration::initial();
        for receipt in &self.claims {
            match (&self.scope.0, receipt.scope_generation.0) {
                (None, None) => (),
                (Some(scope), Some(generation))
                    if scope.was_active(generation)
                        && generation <= scope.status().generation
                        && generation >= previous_generation =>
                {
                    previous_generation = generation;
                }
                _ => return Err(JournalStoreError::Invalid),
            }
            receipt.claim(&self.id).map_err(|_| JournalStoreError::Invalid)?;
            if !workers.insert(receipt.request.worker.as_str())
                || receipt.request.predecessor != previous
                || receipt.epoch.get() <= previous.map_or(1, JournalEpoch::get)
                || (!receipt.execution && receipt.outcome.is_some_and(|outcome| outcome != Outcome::Failed))
            {
                return Err(JournalStoreError::Invalid);
            }
            previous = Some(receipt.epoch);
        }
        if let Some(epoch) = previous {
            let expected = if self.halted { epoch.successor()? } else { epoch };
            if self.epoch != expected || self.recovery_limit == 0 {
                return Err(JournalStoreError::Invalid);
            }
        } else if self.epoch.get() != 1 || self.halted || self.recovery_limit != 0 {
            return Err(JournalStoreError::Invalid);
        }
        let mut total = 0_usize;
        for (digest, bytes) in &self.blobs {
            if ContentHash::parse(digest) != Some(ContentHash::of(bytes)) {
                return Err(JournalStoreError::Invalid);
            }
            total = total.checked_add(bytes.len()).ok_or(JournalStoreError::TooLarge)?;
            if total > MAX_LOAD_BYTES || self.blobs.len() > MAX_LOAD_EVENTS {
                return Err(JournalStoreError::TooLarge);
            }
        }
        if self.admissions.records().len() > MAX_WORKER_ADMISSIONS {
            return Err(JournalStoreError::TooLarge);
        }
        let mut identities = BTreeSet::new();
        let mut destinations = BTreeSet::new();
        for record in self.admissions.records() {
            let admission = record.receipt(&self.id).map_err(|_| JournalStoreError::Invalid)?;
            let request = admission.request();
            if !identities.insert(record.id.as_str())
                || !destinations.insert(record.destination.worker.as_str())
                || request.expected.epoch != request.source.epoch()
                || request.expected.sequence > self.sequence
                || request.destination.predecessor != Some(request.source.epoch())
                || request.destination.worker == *request.source.worker()
                || self.receipt(&request.source).is_err()
                || (record.admitted.is_none()
                    && self
                        .claims
                        .iter()
                        .any(|claim| claim.request.worker == request.destination.worker.as_str()))
            {
                return Err(JournalStoreError::Invalid);
            }
            if let Some(epoch) = record.admitted
                && (epoch != request.source.epoch().successor()?
                    || self
                        .receipt(&WorkerClaim::confirmed(request.destination.clone(), epoch))
                        .is_err())
            {
                return Err(JournalStoreError::Invalid);
            }
        }
        Ok(())
    }

    fn append(&mut self, expected: JournalCursor, event: &[u8]) -> Result<JournalCursor, JournalStoreError> {
        if expected.epoch != self.epoch {
            return Err(JournalStoreError::Fenced);
        }
        let digest = ContentHash::of(event);
        if let Some(previous) = &self.last_append
            && previous.epoch == expected.epoch
            && previous.sequence == expected.sequence
        {
            return if previous.digest == digest && previous.bytes == event.len() {
                expected.successor()
            } else {
                Err(JournalStoreError::ConflictingAppend)
            };
        }
        if self.cursor() != expected {
            return Err(JournalStoreError::Fenced);
        }
        if event.len() > MAX_LOAD_BYTES
            || self.events.len() >= MAX_LOAD_EVENTS
            || self
                .payload_bytes()?
                .checked_add(event.len())
                .is_none_or(|total| total > MAX_LOAD_BYTES)
        {
            return Err(JournalStoreError::TooLarge);
        }
        self.sequence = self.sequence.successor()?;
        self.events.push(event.to_vec());
        self.last_append = Some(AppendReceipt {
            epoch: expected.epoch,
            sequence: expected.sequence,
            digest,
            bytes: event.len(),
        });
        Ok(self.cursor())
    }

    fn checkpoint(&mut self, expected: JournalCursor, snapshot: &[u8]) -> Result<(), JournalStoreError> {
        if self.cursor() != expected {
            return Err(JournalStoreError::Fenced);
        }
        if snapshot.len() > MAX_LOAD_BYTES {
            return Err(JournalStoreError::TooLarge);
        }
        self.snapshot = Some(snapshot.to_vec());
        self.events.clear();
        Ok(())
    }

    fn receipt(&self, claim: &WorkerClaim) -> Result<&ClaimReceipt, HandoffError> {
        self.claims
            .iter()
            .find(|receipt| receipt.epoch == claim.epoch())
            .filter(|receipt| receipt.claim(&self.id).as_ref() == Ok(claim))
            .ok_or(HandoffError::Fenced)
    }

    fn current_mut(&mut self) -> Result<&mut ClaimReceipt, HandoffError> {
        self.claims.last_mut().ok_or(HandoffError::Fenced)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AppendReceipt {
    epoch: JournalEpoch,
    sequence: JournalSequence,
    digest: ContentHash,
    bytes: usize,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    worker: String,
    predecessor: Option<JournalEpoch>,
    deadline: i64,
    recovery_limit: usize,
}

impl From<&ClaimRequest> for Request {
    fn from(request: &ClaimRequest) -> Self {
        Self {
            worker: request.worker.as_str().to_owned(),
            predecessor: request.predecessor,
            deadline: request.deadline.as_millis(),
            recovery_limit: request.recovery_limit.get(),
        }
    }
}

impl Request {
    fn request(&self, id: &JournalId) -> Result<ClaimRequest, HandoffError> {
        Ok(ClaimRequest {
            journal_id: id.clone(),
            worker: WorkerId::new(self.worker.clone())?,
            predecessor: self.predecessor,
            deadline: UnixMillis::new(self.deadline),
            recovery_limit: RecoveryLimit::new(self.recovery_limit)?,
        })
    }
}

#[derive(Default, Serialize)]
#[serde(transparent)]
struct ClaimGeneration(Option<ScopeGeneration>);

impl<'de> Deserialize<'de> for ClaimGeneration {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        ScopeGeneration::deserialize(deserializer).map(|generation| Self(Some(generation)))
    }
}

impl ClaimGeneration {
    fn is_absent(&self) -> bool {
        self.0.is_none()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimReceipt {
    #[serde(default, skip_serializing_if = "ClaimGeneration::is_absent")]
    scope_generation: ClaimGeneration,
    request: Request,
    epoch: JournalEpoch,
    execution: bool,
    started: bool,
    outcome: Option<Outcome>,
    target: Option<Target>,
}

impl ClaimReceipt {
    fn claim(&self, id: &JournalId) -> Result<WorkerClaim, HandoffError> {
        let request = self.request.request(id)?;
        Ok(if self.execution {
            WorkerClaim::confirmed(request, self.epoch)
        } else {
            WorkerClaim::confirmed_terminal(request, self.epoch)
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    turn: NonZeroU64,
    input: Option<JournalId>,
}

impl From<RecoveryTarget> for Target {
    fn from(target: RecoveryTarget) -> Self {
        Self {
            turn: target.turn_id,
            input: target.input,
        }
    }
}

impl From<&Target> for RecoveryTarget {
    fn from(target: &Target) -> Self {
        Self {
            turn_id: target.turn,
            input: target.input.clone(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Completed,
    Failed,
    Cutoff,
    EngineStopped,
}

impl From<Settlement> for Outcome {
    fn from(value: Settlement) -> Self {
        match value {
            Settlement::Completed => Self::Completed,
            Settlement::Failed => Self::Failed,
            Settlement::Cutoff => Self::Cutoff,
            Settlement::EngineStopped => Self::EngineStopped,
        }
    }
}

impl From<Outcome> for Settlement {
    fn from(value: Outcome) -> Self {
        match value {
            Outcome::Completed => Self::Completed,
            Outcome::Failed => Self::Failed,
            Outcome::Cutoff => Self::Cutoff,
            Outcome::EngineStopped => Self::EngineStopped,
        }
    }
}

#[async_trait]
impl JournalStore for DurableJournalStore {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        let (_guard, state) = self.read(id, self.limits.lock_timeout).await?;
        if state.payload_bytes()? > bounds.bytes() || state.events.len() > bounds.events() {
            return Err(JournalStoreError::TooLarge);
        }
        self.confirm().await?;
        Ok(JournalLoad {
            cursor: state.cursor(),
            snapshot: state.snapshot,
            events: state.events,
        })
    }

    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        let (_guard, mut state) = self.read(id, self.limits.lock_timeout).await?;
        let previous = state.cursor();
        let receipt = state.append(expected, event)?;
        if receipt == previous {
            self.confirm().await?;
            return Ok(receipt);
        }
        self.write(&state).await?;
        Ok(receipt)
    }

    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        let (_guard, mut state) = self.read(id, self.limits.lock_timeout).await?;
        state.checkpoint(expected, snapshot)?;
        self.write(&state).await
    }

    async fn put_blob(&self, id: &JournalId, digest: &ContentHash, bytes: &[u8]) -> Result<(), JournalStoreError> {
        if bytes.len() > MAX_LOAD_BYTES {
            return Err(JournalStoreError::TooLarge);
        }
        if ContentHash::of(bytes) != *digest {
            return Err(JournalStoreError::Invalid);
        }
        let (_guard, mut state) = self.read(id, self.limits.lock_timeout).await?;
        if let Some(existing) = state.blobs.get(&digest.to_string()) {
            if existing != bytes {
                return Err(JournalStoreError::ConflictingAppend);
            }
            return self.confirm().await;
        }
        let retained = state.blobs.values().try_fold(bytes.len(), |total, item| {
            total.checked_add(item.len()).ok_or(JournalStoreError::TooLarge)
        })?;
        if retained > MAX_LOAD_BYTES || state.blobs.len() >= MAX_LOAD_EVENTS {
            return Err(JournalStoreError::TooLarge);
        }
        state.blobs.insert(digest.to_string(), bytes.to_vec());
        self.write(&state).await
    }

    async fn get_blob(&self, id: &JournalId, digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        let (_guard, state) = self.read(id, self.limits.lock_timeout).await?;
        self.confirm().await?;
        Ok(state.blobs.get(&digest.to_string()).cloned())
    }
}

#[async_trait]
impl HandoffStore for DurableJournalStore {
    async fn scope_status(&self, journal: &JournalId) -> Result<ScopeStatus, HandoffError> {
        let (_guard, state) = self.read(journal, self.limits.lock_timeout).await?;
        self.confirm().await?;
        Ok(state.scope_status())
    }

    async fn prepare_worker_admission(
        &self,
        request: WorkerAdmissionRequest,
    ) -> Result<WorkerAdmissionReceipt, HandoffError> {
        let (_guard, mut state) = self.read(request.source.journal_id(), self.limits.lock_timeout).await?;
        if let Some(record) = state
            .admissions
            .records()
            .iter()
            .find(|record| record.id == request.id.as_str())
        {
            let receipt = record.receipt(&state.id)?;
            if receipt.request() != &request {
                return Err(HandoffError::AdmissionConflict);
            }
            self.confirm().await?;
            return Ok(receipt);
        }
        self.check_admission(&mut state, &request, HandoffError::Fenced).await?;
        if state
            .admissions
            .records()
            .iter()
            .any(|record| record.destination.worker == request.destination.worker.as_str())
        {
            return Err(HandoffError::AdmissionConflict);
        }
        if state.admissions.records().len() >= MAX_WORKER_ADMISSIONS {
            return Err(JournalStoreError::TooLarge.into());
        }
        let record = StoredAdmission {
            id: request.id.as_str().to_owned(),
            source: state.receipt(&request.source)?.request.clone(),
            source_epoch: request.source.epoch(),
            expected_epoch: request.expected.epoch,
            expected_sequence: request.expected.sequence,
            prefix_fingerprint: request.prefix_fingerprint,
            destination: Request::from(&request.destination),
            metadata: request.metadata.as_bytes().to_vec(),
            admitted: None,
        };
        state.version = state.version.max(2);
        state.admissions.0.get_or_insert_with(Vec::new).push(record);
        self.write(&state).await?;
        Ok(WorkerAdmissionReceipt::confirmed(request))
    }

    async fn admit_worker_admission(&self, admission: &WorkerAdmissionReceipt) -> Result<WorkerClaim, HandoffError> {
        let request = admission.request();
        let (_guard, mut state) = self.read(request.source.journal_id(), self.limits.lock_timeout).await?;
        let index = state
            .admissions
            .records()
            .iter()
            .position(|record| record.id == request.id.as_str())
            .ok_or(HandoffError::AdmissionConflict)?;
        let record = &state.admissions.records()[index];
        if record.receipt(&state.id)? != *admission {
            return Err(HandoffError::AdmissionConflict);
        }
        if let Some(epoch) = record.admitted {
            self.confirm().await?;
            return Ok(WorkerClaim::confirmed(request.destination.clone(), epoch));
        }
        self.check_admission(&mut state, request, HandoffError::AdmissionConflict)
            .await?;
        let claim = self
            .claim_in(&mut state, request.destination.clone(), false, true)
            .await?;
        state.admissions.0.as_mut().ok_or(HandoffError::AdmissionConflict)?[index].admitted = Some(claim.epoch());
        self.write(&state).await?;
        Ok(claim)
    }

    async fn worker_admission(
        &self,
        journal: &JournalId,
        id: &WorkerAdmissionId,
    ) -> Result<Option<WorkerAdmissionStatus>, HandoffError> {
        let (_guard, state) = self.read(journal, self.limits.lock_timeout).await?;
        let status = state
            .admissions
            .records()
            .iter()
            .find(|record| record.id == id.as_str())
            .map(|record| record.status(journal))
            .transpose()?;
        self.confirm().await?;
        Ok(status)
    }

    async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.claim_record(request, false).await
    }

    async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.claim_record(request, true).await
    }

    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        let (_guard, mut state) = self.read(claim.journal_id(), self.limits.lock_timeout).await?;
        self.authority(&mut state, claim).await?;
        if !claim.can_execute() {
            return Err(HandoffError::RecoveryExhausted);
        }
        let current = state.current_mut()?;
        if current.target.is_some() {
            return Err(HandoffError::RecoveryRequired);
        }
        if current.started {
            return Err(HandoffError::AlreadyRunning);
        }
        current.started = true;
        self.write(&state).await?;
        Ok(())
    }

    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.check_current(claim, true)
            .now_or_never()
            .unwrap_or(Err(JournalStoreError::Unavailable.into()))
    }

    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.check_current(claim, false)
            .now_or_never()
            .unwrap_or(Err(JournalStoreError::Unavailable.into()))
    }

    async fn confirm_claim(&self, claim: &WorkerClaim, access: ClaimAccess) -> Result<(), HandoffError> {
        let (_guard, _) = self.confirmed_claim_state(claim, access, None).await?;
        Ok(())
    }

    async fn load_claimed(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
        bounds: LoadBounds,
    ) -> Result<JournalLoad, HandoffError> {
        let (_guard, state) = self.confirmed_claim_state(claim, access, Some(bounds)).await?;
        Ok(JournalLoad {
            cursor: state.cursor(),
            snapshot: state.snapshot,
            events: state.events,
        })
    }

    async fn revoked(&self, claim: &WorkerClaim) {
        loop {
            if self.cancel.is_cancelled() {
                return;
            }
            let Ok((_guard, state)) = self.read(claim.journal_id(), self.limits.lock_timeout).await else {
                return;
            };
            if self.confirm().await.is_err() {
                return;
            }
            let current = state.claims.last();
            if state.scope_status().disposition != ScopeDisposition::Active
                || state.halted
                || state.epoch != claim.epoch()
                || current.is_none_or(|receipt| {
                    receipt.claim(&state.id).as_ref() != Ok(claim)
                        || receipt.outcome.is_some()
                        || receipt.scope_generation.0.unwrap_or(ScopeGeneration::initial())
                            != state.scope_status().generation
                })
            {
                return;
            }
            drop(_guard);
            self.timer.sleep(Duration::from_millis(20)).await;
        }
    }

    async fn recovery_target(
        &self,
        claim: &WorkerClaim,
        proposed: RecoveryTarget,
    ) -> Result<RecoveryTarget, HandoffError> {
        let (_guard, mut state) = self.read(claim.journal_id(), self.limits.lock_timeout).await?;
        if let Some(target) = &state.receipt(claim)?.target {
            self.confirm().await?;
            return Ok(target.into());
        }
        self.authority(&mut state, claim).await?;
        state.current_mut()?.target = Some(proposed.clone().into());
        self.write(&state).await?;
        Ok(proposed)
    }

    async fn bound_recovery_target(&self, claim: &WorkerClaim) -> Result<Option<RecoveryTarget>, HandoffError> {
        let (_guard, state) = self.read(claim.journal_id(), self.limits.lock_timeout).await?;
        self.confirm().await?;
        Ok(state.receipt(claim)?.target.as_ref().map(RecoveryTarget::from))
    }

    async fn settle(&self, claim: &WorkerClaim, outcome: Settlement) -> Result<(), HandoffError> {
        if !claim.can_execute() && outcome != Settlement::Failed {
            return Err(HandoffError::Invalid);
        }
        let (_guard, mut state) = self.read(claim.journal_id(), self.limits.lock_timeout).await?;
        let receipt = state.receipt(claim)?;
        if let Some(previous) = receipt.outcome {
            if Settlement::from(previous) != outcome {
                return Err(HandoffError::Invalid);
            }
            self.confirm().await?;
            return Ok(());
        }
        if receipt.target.is_some() && outcome != Settlement::Failed {
            return Err(HandoffError::Invalid);
        }
        match self.authority(&mut state, claim).await {
            Ok(()) => (),
            Err(HandoffError::Deadline) if matches!(outcome, Settlement::Cutoff | Settlement::EngineStopped) => {
                if self.now(&mut state)? < claim.deadline() {
                    return Err(HandoffError::Deadline);
                }
            }
            Err(error) => return Err(error),
        }
        state.current_mut()?.outcome = Some(outcome.into());
        self.write(&state).await?;
        Ok(())
    }

    async fn settlement(&self, claim: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        let (_guard, state) = self.read(claim.journal_id(), self.limits.lock_timeout).await?;
        self.confirm().await?;
        Ok(state
            .claims
            .iter()
            .find(|receipt| receipt.epoch == claim.epoch() && receipt.claim(&state.id).as_ref() == Ok(claim))
            .and_then(|receipt| receipt.outcome)
            .map(Settlement::from))
    }

    async fn append_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        let (_guard, mut state) = self.read(claim.journal_id(), self.limits.lock_timeout).await?;
        self.authority(&mut state, claim)
            .await
            .map_err(|_| JournalStoreError::Fenced)?;
        if expected.epoch != claim.epoch() {
            return Err(JournalStoreError::Fenced);
        }
        let previous = state.cursor();
        let receipt = state.append(expected, event)?;
        if receipt == previous {
            self.confirm().await?;
            return Ok(receipt);
        }
        self.write(&state).await?;
        Ok(receipt)
    }

    async fn checkpoint_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        let (_guard, mut state) = self.read(claim.journal_id(), self.limits.lock_timeout).await?;
        self.authority(&mut state, claim)
            .await
            .map_err(|_| JournalStoreError::Fenced)?;
        if expected.epoch != claim.epoch() {
            return Err(JournalStoreError::Fenced);
        }
        state.checkpoint(expected, snapshot)?;
        self.write(&state).await
    }
}
