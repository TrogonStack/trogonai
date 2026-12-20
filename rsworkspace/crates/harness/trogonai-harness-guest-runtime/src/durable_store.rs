use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use trogonai_harness_host::handoff::{
    ClaimAccess, ClaimRequest, HandoffError, HandoffStore, RecoveryLimit, RecoveryTarget, Settlement, WorkerClaim,
    WorkerId,
};
use trogonai_harness_host::journal::{
    JournalCursor, JournalEpoch, JournalId, JournalLoad, JournalSequence, JournalStore, JournalStoreError, LoadBounds,
    MAX_LOAD_BYTES,
};
use trogonai_harness_types::{ContentHash, SessionId, UnixMillis};

use super::bindings::trogonstack::trogonai::durable_journal_v1 as wit;
use super::constants::UNDECIDED_REVOCATION_PAUSE;

pub(super) struct BoundStore {
    pub(super) binding: wit::Binding,
    pub(super) session: SessionId,
    pub(super) claim: WorkerClaim,
    started: AtomicBool,
}

impl BoundStore {
    pub(super) fn open(session: &str) -> Result<Arc<Self>, wit::BindingError> {
        let binding = wit::open(session)?;
        binding.check()?;
        let info = binding.info()?;
        Self::from_binding(session, binding, info)
    }

    pub(super) async fn open_confirmed(session: &str) -> Result<Arc<Self>, wit::AdmissionError> {
        let confirmed = wit::open_confirmed(session.to_owned()).await?;
        Self::from_binding(session, confirmed.binding, confirmed.info).map_err(|_| wit::AdmissionError::Denied)
    }

    fn from_binding(
        session: &str,
        binding: wit::Binding,
        info: wit::BindingInfo,
    ) -> Result<Arc<Self>, wit::BindingError> {
        if info.session_id != session {
            return Err(wit::BindingError::Denied);
        }
        let session = SessionId::new(info.session_id).map_err(|_| wit::BindingError::Denied)?;
        let request = ClaimRequest {
            journal_id: JournalId::new(info.journal_id).map_err(|_| wit::BindingError::Denied)?,
            worker: WorkerId::new(info.worker_id).map_err(|_| wit::BindingError::Denied)?,
            predecessor: info
                .predecessor
                .map(|epoch| {
                    NonZeroU64::new(epoch)
                        .map(JournalEpoch::new)
                        .ok_or(wit::BindingError::Denied)
                })
                .transpose()?,
            deadline: UnixMillis::new(info.deadline_ms),
            recovery_limit: RecoveryLimit::new(info.recovery_limit as usize).map_err(|_| wit::BindingError::Denied)?,
        };
        let epoch = JournalEpoch::new(NonZeroU64::new(info.epoch).ok_or(wit::BindingError::Denied)?);
        Ok(Arc::new(Self {
            binding,
            session,
            claim: WorkerClaim::confirmed(request, epoch),
            started: AtomicBool::new(false),
        }))
    }

    pub(super) async fn begin(&self) -> Result<(), wit::BindingError> {
        self.binding.check()?;
        if !self.started.load(Ordering::SeqCst) {
            self.binding.start().await?;
            self.started.store(true, Ordering::SeqCst);
        }
        self.binding.check()
    }

    fn namespace(&self, id: &JournalId) -> Result<(), JournalStoreError> {
        if id != self.claim.journal_id() {
            return Err(JournalStoreError::Invalid);
        }
        self.binding
            .check_current(wit::ClaimAccess::Journal)
            .map_err(authority_error)
            .map_err(|error| match error {
                HandoffError::Storage(error) => error,
                _ => JournalStoreError::Fenced,
            })
    }
}

fn authority_error(error: wit::AuthorityError) -> HandoffError {
    match error {
        wit::AuthorityError::Denied | wit::AuthorityError::Fenced => HandoffError::Fenced,
        wit::AuthorityError::Deadline => HandoffError::Deadline,
        wit::AuthorityError::Unsupported => HandoffError::Unsupported,
        wit::AuthorityError::Unavailable => JournalStoreError::Unavailable.into(),
        wit::AuthorityError::TooLarge => JournalStoreError::TooLarge.into(),
        wit::AuthorityError::Invalid => HandoffError::Invalid,
        wit::AuthorityError::RecoveryRequired => HandoffError::RecoveryRequired,
        wit::AuthorityError::RecoveryExhausted => HandoffError::RecoveryExhausted,
        wit::AuthorityError::AlreadyRunning => HandoffError::AlreadyRunning,
    }
}

fn access(value: ClaimAccess) -> wit::ClaimAccess {
    match value {
        ClaimAccess::Execution => wit::ClaimAccess::Execution,
        ClaimAccess::Journal => wit::ClaimAccess::Journal,
    }
}

fn cursor(value: wit::Cursor) -> Result<JournalCursor, JournalStoreError> {
    Ok(JournalCursor {
        epoch: JournalEpoch::new(NonZeroU64::new(value.epoch).ok_or(JournalStoreError::Invalid)?),
        sequence: JournalSequence::new(value.sequence),
    })
}
fn wire_cursor(value: JournalCursor) -> wit::Cursor {
    wit::Cursor {
        epoch: value.epoch.get(),
        sequence: value.sequence.get(),
    }
}
fn storage_error(error: wit::JournalError) -> JournalStoreError {
    match error {
        wit::JournalError::Fenced => JournalStoreError::Fenced,
        wit::JournalError::ConflictingAppend => JournalStoreError::ConflictingAppend,
        wit::JournalError::Unavailable => JournalStoreError::Unavailable,
        wit::JournalError::TooLarge => JournalStoreError::TooLarge,
        wit::JournalError::Invalid => JournalStoreError::Invalid,
        wit::JournalError::BlobsUnsupported => JournalStoreError::BlobsUnsupported,
    }
}

#[async_trait]
impl JournalStore for BoundStore {
    async fn load(&self, id: &JournalId, bounds: LoadBounds) -> Result<JournalLoad, JournalStoreError> {
        self.namespace(id)?;
        let load = self
            .binding
            .load(bounds.bytes() as u32, bounds.events() as u32)
            .await
            .map_err(storage_error)?;
        self.namespace(id)?;
        let position = cursor(load.cursor)?;
        if position.epoch != self.claim.epoch() {
            return Err(JournalStoreError::Fenced);
        }
        let bytes = load
            .events
            .iter()
            .try_fold(load.snapshot.as_ref().map_or(0usize, Vec::len), |total, event| {
                total.checked_add(event.len())
            })
            .ok_or(JournalStoreError::TooLarge)?;
        if bytes > bounds.bytes() || load.events.len() > bounds.events() {
            return Err(JournalStoreError::TooLarge);
        }
        Ok(JournalLoad {
            cursor: position,
            snapshot: load.snapshot,
            events: load.events,
        })
    }

    async fn append(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.namespace(id)?;
        let actual = self
            .binding
            .append(wire_cursor(expected), event.to_vec())
            .await
            .map_err(storage_error)?;
        self.namespace(id)?;
        cursor(actual)
    }

    async fn checkpoint(
        &self,
        id: &JournalId,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.namespace(id)?;
        self.binding
            .checkpoint(wire_cursor(expected), snapshot.to_vec())
            .await
            .map_err(storage_error)?;
        self.namespace(id)
    }

    async fn put_blob(&self, id: &JournalId, digest: &ContentHash, bytes: &[u8]) -> Result<(), JournalStoreError> {
        self.namespace(id)?;
        if bytes.len() > MAX_LOAD_BYTES {
            return Err(JournalStoreError::TooLarge);
        }
        self.binding
            .put_blob(digest.to_string(), bytes.to_vec())
            .await
            .map_err(storage_error)?;
        self.namespace(id)
    }

    async fn get_blob(&self, id: &JournalId, digest: &ContentHash) -> Result<Option<Vec<u8>>, JournalStoreError> {
        self.namespace(id)?;
        let value = self.binding.get_blob(digest.to_string()).await.map_err(storage_error)?;
        self.namespace(id)?;
        if let Some(bytes) = &value {
            if bytes.len() > MAX_LOAD_BYTES {
                return Err(JournalStoreError::TooLarge);
            }
            if ContentHash::of(bytes) != *digest {
                return Err(JournalStoreError::Invalid);
            }
        }
        Ok(value)
    }
}

#[async_trait]
impl HandoffStore for BoundStore {
    async fn claim(&self, _: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        Err(HandoffError::Unsupported)
    }
    async fn claim_terminal(&self, _: ClaimRequest) -> Result<WorkerClaim, HandoffError> {
        Err(HandoffError::Unsupported)
    }
    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        self.check(claim)?;
        self.begin().await.map_err(|_| HandoffError::Fenced)
    }
    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        if claim != &self.claim {
            return Err(HandoffError::Fenced);
        }
        self.binding
            .check_current(wit::ClaimAccess::Execution)
            .map_err(authority_error)
    }
    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError> {
        if claim != &self.claim {
            return Err(HandoffError::Fenced);
        }
        self.binding
            .check_current(wit::ClaimAccess::Journal)
            .map_err(authority_error)
    }
    async fn confirm_claim(&self, claim: &WorkerClaim, mode: ClaimAccess) -> Result<(), HandoffError> {
        if claim != &self.claim {
            return Err(HandoffError::Fenced);
        }
        self.binding
            .confirm_current(access(mode))
            .await
            .map_err(authority_error)
    }
    async fn load_claimed(
        &self,
        claim: &WorkerClaim,
        mode: ClaimAccess,
        bounds: LoadBounds,
    ) -> Result<JournalLoad, HandoffError> {
        if claim != &self.claim {
            return Err(HandoffError::Fenced);
        }
        let max_bytes = u32::try_from(bounds.bytes()).map_err(|_| JournalStoreError::TooLarge)?;
        let max_events = u32::try_from(bounds.events()).map_err(|_| JournalStoreError::TooLarge)?;
        let value = self
            .binding
            .load_current(access(mode), max_bytes, max_events)
            .await
            .map_err(authority_error)?;
        let position = cursor(value.cursor)?;
        if position.epoch != claim.epoch() {
            return Err(HandoffError::Fenced);
        }
        let bytes = value
            .events
            .iter()
            .try_fold(value.snapshot.as_ref().map_or(0usize, Vec::len), |total, event| {
                total.checked_add(event.len())
            })
            .ok_or(JournalStoreError::TooLarge)?;
        if bytes > bounds.bytes() || value.events.len() > bounds.events() {
            return Err(JournalStoreError::TooLarge.into());
        }
        Ok(JournalLoad {
            cursor: position,
            snapshot: value.snapshot,
            events: value.events,
        })
    }
    async fn revoked(&self, claim: &WorkerClaim) {
        // The host watches its own store. A check is a durable write there, so polling
        // one here would hold the journal lock against the turn's own appends.
        loop {
            self.binding.revoked().await;
            if !matches!(
                self.check(claim),
                Ok(()) | Err(HandoffError::Storage(JournalStoreError::Unavailable))
            ) {
                return;
            }
            super::bindings::wasi::clocks::monotonic_clock::wait_for(UNDECIDED_REVOCATION_PAUSE.as_nanos() as u64)
                .await;
        }
    }
    async fn recovery_target(&self, _: &WorkerClaim, _: RecoveryTarget) -> Result<RecoveryTarget, HandoffError> {
        Err(HandoffError::Unsupported)
    }
    async fn bound_recovery_target(&self, _: &WorkerClaim) -> Result<Option<RecoveryTarget>, HandoffError> {
        Err(HandoffError::Unsupported)
    }
    async fn settle(&self, _: &WorkerClaim, _: Settlement) -> Result<(), HandoffError> {
        Err(HandoffError::Unsupported)
    }
    async fn settlement(&self, _: &WorkerClaim) -> Result<Option<Settlement>, HandoffError> {
        Err(HandoffError::Unsupported)
    }
    async fn append_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError> {
        self.check(claim).map_err(|_| JournalStoreError::Fenced)?;
        self.append(claim.journal_id(), expected, event).await
    }
    async fn checkpoint_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError> {
        self.check(claim).map_err(|_| JournalStoreError::Fenced)?;
        self.checkpoint(claim.journal_id(), expected, snapshot).await
    }
}
