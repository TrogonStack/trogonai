//! Durable journal and worker receipts through admitted private storage.

use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use trogonai_harness_host::authority::{Authority, ClaimKind, Transaction};
use trogonai_harness_host::handoff::{
    ClaimAccess, ClaimRequest, HandoffError, HandoffStore, RecoveryTarget, Settlement, WorkerAdmissionId,
    WorkerAdmissionReceipt, WorkerAdmissionRequest, WorkerAdmissionStatus, WorkerClaim,
};
use trogonai_harness_host::journal::{
    JournalCursor, JournalEpoch, JournalId, JournalLoad, JournalSequence, JournalStore, JournalStoreError, LoadBounds,
    MAX_LOAD_BYTES, MAX_LOAD_EVENTS,
};
use trogonai_harness_host::private_state::{HostFailureError, LeafName, PrivateFileLock, PrivateStore};
use trogonai_harness_host::scope_lifecycle::{ScopeAdminError, ScopeChange, ScopeChangeReceipt, ScopeStatus};
use trogonai_harness_host::{CancelToken, Clock, Timer};
use trogonai_harness_types::{ContentHash, UnixMillis};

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

    #[expect(
        clippy::expect_used,
        reason = "a hex digest and a fixed extension always name one directory entry"
    )]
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

    /// The authority clock as one decision samples it.
    fn sample(&self) -> Option<UnixMillis> {
        UnixMillis::from_system_time(self.clock.now())
    }

    /// Runs one authority decision on `state`, held under its journal lock.
    /// What the decision changed is written, including a refusal that must
    /// be durable before it is answered; what it only read is confirmed.
    async fn decide_in<T, E>(
        &self,
        state: &mut State,
        prefix: bool,
        decide: impl FnOnce(&mut Transaction<'_>) -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<JournalStoreError>,
    {
        let cursor = state.cursor();
        // The decision only reads the prefix, so it is lent out, not copied.
        let prefix = prefix.then(|| JournalLoad {
            cursor,
            snapshot: state.snapshot.take(),
            events: std::mem::take(&mut state.events),
        });
        let mut transaction = Transaction::new(
            &state.id,
            std::mem::take(&mut state.authority),
            cursor,
            prefix.as_ref(),
            self.sample(),
        );
        let result = decide(&mut transaction);
        let (authority, epoch, changed) = transaction.into_parts();
        state.authority = authority;
        if let Some(prefix) = prefix {
            state.snapshot = prefix.snapshot;
            state.events = prefix.events;
        }
        if changed {
            if epoch != state.epoch {
                // A new writer epoch fences every older append retry.
                state.epoch = epoch;
                state.last_append = None;
            }
            self.write(state).await?;
        } else if result.is_ok() {
            self.confirm().await?;
        }
        result
    }

    /// Locks `id`'s journal and runs one authority decision on it.
    async fn decide<T, E>(
        &self,
        id: &JournalId,
        prefix: bool,
        decide: impl FnOnce(&mut Transaction<'_>) -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<JournalStoreError>,
    {
        let (_guard, mut state) = self.read(id, self.limits.lock_timeout).await?;
        self.decide_in(&mut state, prefix, decide).await
    }

    /// Reads `id`'s authority after confirming its durability.
    async fn inspect<T>(
        &self,
        id: &JournalId,
        read: impl FnOnce(&Authority) -> Result<T, HandoffError>,
    ) -> Result<T, HandoffError> {
        let (_guard, state) = self.read(id, self.limits.lock_timeout).await?;
        self.confirm().await?;
        read(&state.authority)
    }

    pub(crate) async fn change_scope_policy(
        &self,
        journal: &JournalId,
        change: ScopeChange,
    ) -> Result<ScopeChangeReceipt, ScopeAdminError> {
        self.decide(journal, false, |transaction| transaction.change_scope(change))
            .await
    }

    /// Confirms `claim` under the journal lock, waiting no longer than its
    /// deadline, and retains the clock's high-water. The clock sampled before
    /// the wait is this operation's own floor: a higher durable clock written
    /// by another handle meanwhile is not a rollback; only a live clock behind
    /// that floor is.
    async fn confirmed_claim_state(
        &self,
        claim: &WorkerClaim,
        access: ClaimAccess,
        bounds: Option<LoadBounds>,
    ) -> Result<(PrivateFileLock, State), HandoffError> {
        let sampled_clock = self.sample().ok_or(HandoffError::Deadline)?;
        let remaining = Duration::from_millis(
            u64::try_from(claim.deadline().as_millis().saturating_sub(sampled_clock.as_millis())).unwrap_or(0),
        );
        let wait = self.limits.lock_timeout.min(remaining);
        let (guard, mut state) = self.read(claim.journal_id(), wait).await?;
        if self.cancel.is_cancelled() {
            return Err(JournalStoreError::Unavailable.into());
        }
        let too_large = match bounds {
            Some(bounds) => state.payload_bytes()? > bounds.bytes() || state.events.len() > bounds.events(),
            None => false,
        };
        self.decide_in(&mut state, false, |transaction| -> Result<(), HandoffError> {
            transaction.raise_clock_floor(sampled_clock);
            transaction.confirm(claim, access)?;
            if too_large {
                return Err(JournalStoreError::TooLarge.into());
            }
            Ok(())
        })
        .await?;
        if self.cancel.is_cancelled() {
            return Err(JournalStoreError::Unavailable.into());
        }
        Ok((guard, state))
    }

    /// The synchronous effect-boundary check, which persists the clock it saw.
    async fn check_current(&self, claim: &WorkerClaim, access: ClaimAccess) -> Result<(), HandoffError> {
        let (_guard, mut state) = self.read(claim.journal_id(), Duration::ZERO).await?;
        self.decide_in(&mut state, false, |transaction| {
            transaction.current(claim, access)?;
            transaction.persist();
            Ok(())
        })
        .await
    }

    /// A claimed write: `write` runs only while `claim` is current, under the
    /// same lock its authority was checked with, and persists the clock the
    /// check saw along with the journal change it reports.
    async fn claimed<T>(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        write: impl FnOnce(&mut State) -> Result<(T, bool), JournalStoreError>,
    ) -> Result<T, JournalStoreError> {
        let (_guard, mut state) = self.read(claim.journal_id(), self.limits.lock_timeout).await?;
        let mut transaction = Transaction::new(
            &state.id,
            std::mem::take(&mut state.authority),
            state.cursor(),
            None,
            self.sample(),
        );
        let authorized = transaction.current(claim, ClaimAccess::Journal);
        let (authority, _, changed) = transaction.into_parts();
        state.authority = authority;
        if authorized.is_err() {
            if changed {
                // An observed expiry is retained before it is refused.
                self.write(&state).await?;
            }
            return Err(JournalStoreError::Fenced);
        }
        if expected.epoch != claim.epoch() {
            return Err(JournalStoreError::Fenced);
        }
        let (result, changed) = write(&mut state)?;
        if changed {
            self.write(&state).await?;
        } else {
            // An exact retry wrote nothing; its receipt still needs the barrier.
            self.confirm().await?;
        }
        Ok(result)
    }
}

fn storage_error(error: HostFailureError) -> JournalStoreError {
    match error {
        HostFailureError::TooLarge => JournalStoreError::TooLarge,
        _ => JournalStoreError::Unavailable,
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    id: JournalId,
    epoch: JournalEpoch,
    sequence: JournalSequence,
    snapshot: Option<Vec<u8>>,
    events: Vec<Vec<u8>>,
    last_append: Option<AppendReceipt>,
    blobs: BTreeMap<String, Vec<u8>>,
    authority: Authority,
}

impl State {
    fn empty(id: JournalId) -> Self {
        Self {
            id,
            epoch: JournalEpoch::new(NonZeroU64::MIN),
            sequence: JournalSequence::default(),
            snapshot: None,
            events: Vec::new(),
            last_append: None,
            blobs: BTreeMap::new(),
            authority: Authority::default(),
        }
    }

    fn cursor(&self) -> JournalCursor {
        JournalCursor {
            epoch: self.epoch,
            sequence: self.sequence,
        }
    }

    fn into_load(self) -> JournalLoad {
        JournalLoad {
            cursor: self.cursor(),
            snapshot: self.snapshot,
            events: self.events,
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
        if self.id != *id
            || self.sequence.get() < self.events.len() as u64
            || (self.snapshot.is_none() && self.sequence.get() != self.events.len() as u64)
        {
            return Err(JournalStoreError::Invalid);
        }
        if self.events.len() > MAX_LOAD_EVENTS || self.payload_bytes()? > MAX_LOAD_BYTES {
            return Err(JournalStoreError::TooLarge);
        }
        if let Some(receipt) = &self.last_append
            && (receipt.epoch != self.epoch || receipt.sequence.successor()? != self.sequence)
        {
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
        self.authority.validate(id, self.cursor())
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
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AppendReceipt {
    epoch: JournalEpoch,
    sequence: JournalSequence,
    digest: ContentHash,
    bytes: usize,
}

#[async_trait]
impl JournalStore for DurableJournalStore {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        let (_guard, state) = self.read(id, self.limits.lock_timeout).await?;
        if state.payload_bytes()? > bounds.bytes() || state.events.len() > bounds.events() {
            return Err(JournalStoreError::TooLarge);
        }
        self.confirm().await?;
        Ok(state.into_load())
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
        self.inspect(journal, |authority| Ok(authority.scope_status())).await
    }

    async fn prepare_worker_admission(
        &self,
        request: WorkerAdmissionRequest,
    ) -> Result<WorkerAdmissionReceipt, HandoffError> {
        self.decide(request.source.journal_id(), true, |transaction| {
            transaction.prepare(&request)
        })
        .await
    }

    async fn admit_worker_admission(&self, admission: &WorkerAdmissionReceipt) -> Result<WorkerClaim, HandoffError> {
        self.decide(admission.request().source.journal_id(), true, |transaction| {
            transaction.admit(admission)
        })
        .await
    }

    async fn worker_admission(
        &self,
        journal: &JournalId,
        id: &WorkerAdmissionId,
    ) -> Result<Option<WorkerAdmissionStatus>, HandoffError> {
        self.inspect(journal, |authority| authority.worker_admission(journal, id))
            .await
    }

    async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.decide(&request.journal_id.clone(), false, |transaction| {
            transaction.claim(request, ClaimKind::Execution)
        })
        .await
    }

    async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        self.decide(&request.journal_id.clone(), false, |transaction| {
            transaction.claim(request, ClaimKind::Terminal)
        })
        .await
    }

    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.decide(claim.journal_id(), false, |transaction| transaction.start(claim))
            .await
    }

    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.check_current(claim, ClaimAccess::Execution)
            .now_or_never()
            .unwrap_or(Err(JournalStoreError::Unavailable.into()))
    }

    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.check_current(claim, ClaimAccess::Journal)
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
        Ok(state.into_load())
    }

    async fn revoked(&self, claim: &WorkerClaim) {
        loop {
            if self.cancel.is_cancelled() {
                return;
            }
            let Ok((_guard, state)) = self.read(claim.journal_id(), self.limits.lock_timeout).await else {
                return;
            };
            if self.confirm().await.is_err() || state.authority.revokes(&state.id, state.epoch, claim) {
                return;
            }
            drop(_guard);
            // Waiters check the claim only once this returns, so it must not outwait the deadline.
            if self.sample().is_none_or(|now| now >= claim.deadline()) {
                return;
            }
            self.timer.sleep(Duration::from_millis(20)).await;
        }
    }

    async fn recovery_target(
        &self,
        claim: &WorkerClaim,
        proposed: RecoveryTarget,
    ) -> Result<RecoveryTarget, HandoffError> {
        self.decide(claim.journal_id(), false, |transaction| {
            transaction.recovery_target(claim, proposed)
        })
        .await
    }

    async fn bound_recovery_target(&self, claim: &WorkerClaim) -> Result<Option<RecoveryTarget>, HandoffError> {
        self.inspect(claim.journal_id(), |authority| {
            authority.bound_recovery_target(claim.journal_id(), claim)
        })
        .await
    }

    async fn settle(&self, claim: &WorkerClaim, outcome: Settlement) -> Result<(), HandoffError> {
        self.decide(claim.journal_id(), false, |transaction| {
            transaction.settle(claim, outcome)
        })
        .await
    }

    async fn settlement(&self, claim: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        self.inspect(claim.journal_id(), |authority| {
            Ok(authority.settlement(claim.journal_id(), claim))
        })
        .await
    }

    async fn append_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.claimed(claim, expected, |state| {
            let previous = state.cursor();
            let receipt = state.append(expected, event)?;
            Ok((receipt, receipt != previous))
        })
        .await
    }

    async fn checkpoint_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.claimed(claim, expected, |state| {
            Ok((state.checkpoint(expected, snapshot)?, true))
        })
        .await
    }
}
