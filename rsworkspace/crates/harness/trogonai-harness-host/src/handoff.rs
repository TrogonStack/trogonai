//! Host-owned worker claims over opaque session journals.

use std::num::{NonZeroU64, NonZeroUsize};

use async_trait::async_trait;
use trogonai_harness_types::hash::ContentHasher;
use trogonai_harness_types::{ContentHash, UnixMillis};

use crate::journal::{
    JournalCursor, JournalEpoch, JournalId, JournalLoad, JournalStore, JournalStoreError, LoadBounds,
};

/// Maximum successor claims allowed for one unresolved turn.
pub const MAX_RECOVERY_CLAIMS: usize = 64;
/// Maximum terminal repair claims before a session remains durably halted.
pub const MAX_TERMINAL_REPAIRS: usize = 2;
/// Maximum immutable worker-admission identities retained per journal.
pub const MAX_WORKER_ADMISSIONS: usize = 64;
/// Maximum immutable host metadata bytes bound to one worker admission.
pub const MAX_WORKER_ADMISSION_BYTES: usize = 8 * 1024;

/// A bounded successor budget for one unresolved turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryLimit(NonZeroUsize);

impl RecoveryLimit {
    /// Validates a positive budget within the host protocol limit.
    pub fn new(value: usize) -> Result<Self, HandoffError> {
        if value > MAX_RECOVERY_CLAIMS {
            return Err(HandoffError::Invalid);
        }
        NonZeroUsize::new(value).map(Self).ok_or(HandoffError::Invalid)
    }

    /// Maximum successor claims before terminal settlement.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0.get()
    }
}

impl Default for RecoveryLimit {
    fn default() -> Self {
        Self(NonZeroUsize::new(8).expect("positive default recovery budget"))
    }
}

/// A bounded identity for a worker invocation.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorkerId(String);

impl WorkerId {
    /// Validates a nonempty identity bounded to 128 UTF-8 bytes.
    pub fn new(value: impl Into<String>) -> Result<Self, HandoffError> {
        let value = value.into();
        if value.is_empty() || value.len() > 128 || value.chars().any(char::is_control) {
            return Err(HandoffError::Invalid);
        }
        Ok(Self(value))
    }

    /// The worker invocation identity.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A compare-and-swap request for bounded worker authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimRequest {
    /// The session journal receiving work.
    pub journal_id: JournalId,
    /// A unique identity for this worker invocation.
    pub worker: WorkerId,
    /// The previous claim epoch, absent only before the first claim.
    pub predecessor: Option<JournalEpoch>,
    /// The exclusive wall-clock limit on worker authority.
    pub deadline: UnixMillis,
    /// Maximum successor claims before the unresolved turn must settle.
    pub recovery_limit: RecoveryLimit,
}

/// The operations a worker receipt can authorize.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimAuthority {
    /// Model execution and external effect admission are permitted.
    Execution,
    /// Only native journal terminal repair is permitted.
    SettlementOnly,
}

/// Which existing claim rights an asynchronous host operation must validate.
/// This selects validation; it neither grants authority nor upgrades a claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimAccess {
    /// Requires current execution authority, including unresolved-repair restrictions.
    Execution,
    /// Permits the claim's existing journal rights, including terminal-only repair.
    Journal,
}

/// A host-confirmed claim whose fields cannot be changed by its holder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerClaim {
    request: ClaimRequest,
    epoch: JournalEpoch,
    authority: ClaimAuthority,
}

impl WorkerClaim {
    /// Constructs a receipt after an atomic durable claim acknowledgement.
    #[must_use]
    pub fn confirmed(request: ClaimRequest, epoch: JournalEpoch) -> Self {
        Self {
            request,
            epoch,
            authority: ClaimAuthority::Execution,
        }
    }

    /// Constructs a receipt that can only finalize exhausted journal work.
    #[must_use]
    pub fn confirmed_terminal(request: ClaimRequest, epoch: JournalEpoch) -> Self {
        Self {
            request,
            epoch,
            authority: ClaimAuthority::SettlementOnly,
        }
    }

    /// Whether this receipt can authorize model requests or external effects.
    #[must_use]
    pub const fn can_execute(&self) -> bool {
        matches!(self.authority, ClaimAuthority::Execution)
    }

    /// The claimed session journal.
    #[must_use]
    pub fn journal_id(&self) -> &JournalId {
        &self.request.journal_id
    }

    /// The worker invocation.
    #[must_use]
    pub fn worker(&self) -> &WorkerId {
        &self.request.worker
    }

    /// The journal writer epoch granted atomically with the claim.
    #[must_use]
    pub const fn epoch(&self) -> JournalEpoch {
        self.epoch
    }

    /// The exclusive worker authority deadline.
    #[must_use]
    pub const fn deadline(&self) -> UnixMillis {
        self.request.deadline
    }

    /// The bounded recovery policy acknowledged with this host claim.
    #[must_use]
    pub const fn recovery_limit(&self) -> RecoveryLimit {
        self.request.recovery_limit
    }

    /// The claim superseded by this worker.
    #[must_use]
    pub const fn predecessor(&self) -> Option<JournalEpoch> {
        self.request.predecessor
    }
}

/// A bounded identity for one exact host-owned ownership admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerAdmissionId(WorkerId);

impl WorkerAdmissionId {
    /// Validates an identity without granting execution authority.
    pub fn new(value: impl Into<String>) -> Result<Self, HandoffError> {
        WorkerId::new(value).map(Self)
    }

    /// The immutable admission identity within a journal.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// Bounded immutable host configuration evidence, excluding live capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerAdmissionMetadata(Vec<u8>);

impl WorkerAdmissionMetadata {
    /// Refuses empty or oversized host metadata before store admission.
    pub fn new(bytes: Vec<u8>) -> Result<Self, HandoffError> {
        if bytes.is_empty() || bytes.len() > MAX_WORKER_ADMISSION_BYTES {
            return Err(HandoffError::Invalid);
        }
        Ok(Self(bytes))
    }

    /// Exact host-owned decoder/profile/endpoint evidence; not permission itself.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// Immutable preparation compared atomically with the source's actual journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerAdmissionRequest {
    /// The bounded identity retained for exact retry or conflict.
    pub id: WorkerAdmissionId,
    /// Current source authority validated in the preparation transaction.
    pub source: WorkerClaim,
    /// Exact source cursor, including the epoch being superseded.
    pub expected: JournalCursor,
    /// Fingerprint of the actual acknowledged snapshot/tail, verified under lock.
    pub prefix_fingerprint: ContentHash,
    /// Exact invocation allowed to acquire the prepared ownership.
    pub destination: ClaimRequest,
    /// Immutable host-admitted configuration, never credentials or live resources.
    pub metadata: WorkerAdmissionMetadata,
}

/// Evidence of a durably prepared binding; the store must verify it on admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerAdmissionReceipt(WorkerAdmissionRequest);

impl WorkerAdmissionReceipt {
    /// Constructs evidence after the backend's atomic preparation acknowledgement.
    #[must_use]
    pub fn confirmed(request: WorkerAdmissionRequest) -> Self {
        Self(request)
    }

    /// Immutable binding that must match the backend's retained identity.
    #[must_use]
    pub const fn request(&self) -> &WorkerAdmissionRequest {
        &self.0
    }
}

/// Retained admission evidence; reading it never authorizes new execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerAdmissionStatus {
    /// The source binding is durable but no destination invocation was admitted.
    Prepared(WorkerAdmissionReceipt),
    /// The destination claim and admitted phase were acknowledged atomically.
    Admitted {
        /// Exact immutable preparation retained after expiry or takeover.
        admission: WorkerAdmissionReceipt,
        /// Original destination claim, still subject to current-authority checks.
        claim: WorkerClaim,
    },
}

/// Fingerprints framed acknowledged bytes, excluding the epoch changed by admission.
#[must_use]
pub fn worker_admission_fingerprint(load: &JournalLoad) -> ContentHash {
    let mut digest = ContentHasher::new();
    digest.update(b"portable-worker-prefix/v1");
    digest.update(&load.cursor.sequence.get().to_le_bytes());
    if let Some(snapshot) = &load.snapshot {
        digest.update(&[1]);
        digest.update(&(snapshot.len() as u64).to_le_bytes());
        digest.update(snapshot);
    } else {
        digest.update(&[0]);
    }
    digest.update(&(load.events.len() as u64).to_le_bytes());
    for event in &load.events {
        digest.update(&(event.len() as u64).to_le_bytes());
        digest.update(event);
    }
    digest.finish()
}

/// The native journal work bound once before terminal repair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryTarget {
    /// The journal turn ordinal at repair acquisition.
    pub turn_id: NonZeroU64,
    /// The pending input to withdraw when the turn had not started.
    pub input: Option<JournalId>,
}

/// A durable outcome for one worker invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settlement {
    /// The turn completed and its history is durable.
    Completed,
    /// The turn failed terminally.
    Failed,
    /// A bounded worker yielded an unresolved turn.
    Cutoff,
    /// The engine stopped before completing the turn.
    EngineStopped,
}

/// Why worker authority could not be established or used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HandoffError {
    /// The backing store does not implement atomic worker admission.
    #[error("atomic worker admission is unsupported")]
    Unsupported,
    /// Ordinary claim cannot bypass a retained prepared admission.
    #[error("prepared worker admission requires its exact admission receipt")]
    AdmissionRequired,
    /// An admission identity, invocation binding or acknowledged preimage conflicts.
    #[error("worker admission conflicts with retained evidence")]
    AdmissionConflict,
    /// The requested identity, deadline, or settlement was invalid.
    #[error("invalid worker handoff request")]
    Invalid,
    /// A predecessor or worker claim was superseded.
    #[error("worker claim fenced")]
    Fenced,
    /// The worker authority deadline elapsed or the host clock moved backward.
    #[error("worker authority deadline reached")]
    Deadline,
    /// The invocation must finish its bound failed-work cleanup.
    #[error("worker failure recovery required")]
    RecoveryRequired,
    /// This confirmed invocation already began execution.
    #[error("worker invocation already running")]
    AlreadyRunning,
    /// The unresolved turn exhausted its recovery budget.
    #[error("worker recovery budget exhausted")]
    RecoveryExhausted,
    /// Durable journal storage could not acknowledge an operation.
    #[error(transparent)]
    Storage(#[from] JournalStoreError),
}

/// Host-owned durable claims, settlements, and atomically fenced journal writes.
///
/// Claim acknowledgement must persist the lease and advance the journal epoch
/// together. An exact retry returns the original receipt. Every effect boundary
/// checks the current claim against the host clock; claimed writes perform that
/// check in the same transaction as the write. Settlement receipts remain
/// readable after expiry or takeover. Unresolved-turn recovery counts survive
/// restart and cannot reset on queued input or journal appends. Terminal repairs
/// are also bounded; exhaustion durably halts execution while retaining queued
/// input. Hosts must fail
/// closed if their authority clock moves backward. External effects that were
/// already dispatched cannot be rolled back or automatically replayed.
#[async_trait]
pub trait HandoffStore: JournalStore {
    /// Reads durable host disposition without changing policy or granting authority.
    ///
    /// Only backends with the scope contract may report legacy-absent data as
    /// Active at generation one. An unknown backend must refuse, never assume
    /// Active. Every claim/effect/claimed-write transaction must enforce policy
    /// and bind its claim generation so explicit resume cannot revive old claims.
    async fn scope_status(&self, _journal: &JournalId) -> Result<crate::scope_lifecycle::ScopeStatus, HandoffError> {
        Err(HandoffError::Unsupported)
    }

    /// Atomically binds current source authority and its actual prefix to a destination.
    ///
    /// The same per-session transaction must order preparation against ordinary
    /// claims. If claim wins first, no authoritative preparation may be published.
    /// A prepared invocation cannot be acquired through ordinary claim. Exact
    /// retries retain the original binding and must establish durability before
    /// returning its receipt. Conflicts, deadlines and capacity refuse effects.
    /// At most MAX_WORKER_ADMISSIONS immutable identities may be retained.
    async fn prepare_worker_admission(
        &self,
        _request: WorkerAdmissionRequest,
    ) -> Result<WorkerAdmissionReceipt, HandoffError> {
        Err(HandoffError::Unsupported)
    }

    /// Atomically acquires the exact destination claim and records admitted evidence.
    ///
    /// Verify retained preparation, current predecessor, actual prefix, deadline,
    /// metadata and worker identity in the same transaction as epoch acquisition.
    /// An exact uncertain retry returns the same claim without admitting another
    /// start. Existing recovery, terminal repair and clock fencing still apply.
    /// A caller-created receipt is never sufficient without a matching record.
    async fn admit_worker_admission(&self, _admission: &WorkerAdmissionReceipt) -> Result<WorkerClaim, HandoffError> {
        Err(HandoffError::Unsupported)
    }

    /// Reads bounded retained evidence without granting or reviving authority.
    async fn worker_admission(
        &self,
        _journal: &JournalId,
        _id: &WorkerAdmissionId,
    ) -> Result<Option<WorkerAdmissionStatus>, HandoffError> {
        Err(HandoffError::Unsupported)
    }

    /// Durably claims a session with an exact predecessor comparison.
    /// Reserved Prepared invocations must use admit_worker_admission instead.
    async fn claim(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError>;

    /// Claims only terminal journal repair after the recovery budget is exhausted.
    async fn claim_terminal(&self, request: ClaimRequest) -> Result<WorkerClaim, HandoffError>;

    /// Durably admits execution once for a confirmed invocation.
    /// An uncertain acknowledgement must not be retried as new execution.
    async fn start(&self, claim: &WorkerClaim) -> Result<(), HandoffError>;

    /// Checks current host authority synchronously at an effect boundary.
    fn check(&self, claim: &WorkerClaim) -> Result<(), HandoffError>;

    /// Checks authority for journal work, including terminal-only repair.
    fn check_journal(&self, claim: &WorkerClaim) -> Result<(), HandoffError>;

    /// Awaits confirmed authority without changing synchronous effect checks.
    ///
    /// Implementations use finite configured lock waits, the claim deadline, and
    /// host cancellation. Under the stable store lock they validate the exact
    /// namespace, epoch, invocation, scope generation/disposition, settlement,
    /// recovery rights and authority clock, then durably retain its high-water
    /// before success or an observed expiry refusal. Storage uncertainty never
    /// proves authority. Unsupported hosts refuse instead of falling back to a
    /// synchronous sample. Success is not a reusable external-dispatch permit.
    async fn confirm_claim(&self, _claim: &WorkerClaim, _access: ClaimAccess) -> Result<(), HandoffError> {
        Err(HandoffError::Unsupported)
    }

    /// Loads a complete confirmed prefix under the exact claim and access mode.
    ///
    /// Apply the same bounded wait, cancellation, authority and durable clock
    /// rules as `confirm_claim` in the same stable-lock transaction as the read.
    /// The returned cursor must match the claim's epoch; namespace comes only
    /// from the host-confirmed claim. Enforce both load bounds and confirm the
    /// retained prefix's durability before returning it, including after an
    /// uncertain acknowledgement. Never substitute an unclaimed read or a
    /// cached authority sample. This read grants no reusable dispatch permit.
    async fn load_claimed(
        &self,
        _claim: &WorkerClaim,
        _access: ClaimAccess,
        _bounds: LoadBounds,
    ) -> Result<JournalLoad, HandoffError> {
        Err(HandoffError::Unsupported)
    }

    /// Wakes when a successor or settlement revokes this claim.
    async fn revoked(&self, claim: &WorkerClaim);

    /// Durably binds a repair target once and returns its original identity on retry.
    /// A stored target remains readable after settlement or takeover; a different
    /// proposed target cannot redirect a previous invocation's terminal cleanup.
    async fn recovery_target(
        &self,
        claim: &WorkerClaim,
        proposed: RecoveryTarget,
    ) -> Result<RecoveryTarget, HandoffError>;

    /// Reads the bound terminal repair target without admitting execution again.
    /// Exact invocation receipts remain readable after expiry or takeover.
    async fn bound_recovery_target(&self, claim: &WorkerClaim) -> Result<Option<RecoveryTarget>, HandoffError>;

    /// Durably settles an invocation without altering its native journal bytes.
    async fn settle(&self, claim: &WorkerClaim, outcome: Settlement) -> Result<(), HandoffError>;

    /// Reads a durable receipt even after its claim is no longer current.
    async fn settlement(&self, claim: &WorkerClaim) -> Result<Option<Settlement>, HandoffError>;

    /// Checks claim authority and appends atomically.
    async fn append_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        event: &[u8],
    ) -> Result<JournalCursor, JournalStoreError>;

    /// Checks claim authority and checkpoints atomically.
    async fn checkpoint_claimed(
        &self,
        claim: &WorkerClaim,
        expected: JournalCursor,
        snapshot: &[u8],
    ) -> Result<(), JournalStoreError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_metadata_and_identity_are_bounded_before_store_effects() {
        assert_eq!(WorkerAdmissionMetadata::new(Vec::new()), Err(HandoffError::Invalid));
        assert_eq!(
            WorkerAdmissionMetadata::new(vec![0; MAX_WORKER_ADMISSION_BYTES + 1]),
            Err(HandoffError::Invalid)
        );
        assert_eq!(
            WorkerAdmissionMetadata::new(vec![0; MAX_WORKER_ADMISSION_BYTES])
                .expect("exact finite metadata bound")
                .as_bytes()
                .len(),
            MAX_WORKER_ADMISSION_BYTES
        );
        assert_eq!(WorkerAdmissionId::new(""), Err(HandoffError::Invalid));
        assert_eq!(WorkerAdmissionId::new("x".repeat(129)), Err(HandoffError::Invalid));
    }

    #[test]
    fn recovery_limit_rejects_zero_and_unbounded_host_recovery() {
        assert_eq!(RecoveryLimit::new(0), Err(HandoffError::Invalid));
        assert_eq!(RecoveryLimit::new(MAX_RECOVERY_CLAIMS + 1), Err(HandoffError::Invalid));
        assert!(RecoveryLimit::default().get() <= MAX_RECOVERY_CLAIMS);
    }

    #[test]
    fn worker_identity_rejects_empty_overlong_and_control_values() {
        for value in ["".to_owned(), "x".repeat(129), "worker\n".to_owned()] {
            assert_eq!(WorkerId::new(value), Err(HandoffError::Invalid));
        }
    }
}
