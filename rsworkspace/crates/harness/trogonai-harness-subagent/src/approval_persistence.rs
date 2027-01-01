//! The durable backing for the in-memory approval registry.
//!
//! Nothing here is written without holding a lock on every session in the
//! child's ancestry at once. An approval is a fact about a chain: the child
//! that asked, the root that answers, and every parent in between, and one
//! answer can change the root's grants and the child's queue in the same
//! breath. Taking the chain's locks in sorted order is what stops two answers
//! in two processes from taking them in opposite orders and stopping there,
//! which is why the ids are sorted before anything is opened rather than after.
//!
//! The chain is also revalidated after it is locked, never before. Reading a
//! parent and then locking it leaves a window in which the parent changed; the
//! reference closes that window by walking the ancestry again with every lock
//! already held, and so does this.

use trogonai_harness_host::trace_log;
#[cfg(test)]
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::subagent_control::SubagentControlError;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::{SessionId, UnixMillis};

use crate::approval_registry::{
    ApprovalPersistence, PersistedApproval, PersistenceError, TRACE_SCOPE, WorkerResponse, answer_label, trace_id,
};
use crate::command::RelationshipAction;
use crate::communication::{
    Approval, ApprovalContext, ApprovalDecision, ApprovalKind, ApprovalResponse, ApprovalStatus, ApprovalSubject,
    DeliveryInput, DeliveryPayload, IdentityFingerprint, Invalidation, Ledger, MutationError,
};
use crate::communication_manager::Error as ManagerError;
use crate::communication_store;
use crate::control_store;
use crate::lifecycle::State;
use crate::name::OperationId;
use crate::queue::{QueueStatus, QueuedMessage};
use crate::scheduler_persistence::{ControlRecords, LedgerRecords, SchedulerPersistence, SchedulerTransaction};
use crate::work_events::{self, ApprovalTransition, GenerationExhaustedError};

mod constants;

use constants::MAX_ANCESTRY_DEPTH;

/// What writing an approval down refused with.
///
/// Wider than the registry's [`PersistenceError`] on purpose. The registry only
/// needs to know whether the write landed, so it sees two answers; a caller of
/// this module directly, such as the one that resumes a relationship change, can
/// tell a busy lock from a record that will not hold the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DurableError {
    /// The child has no parent, or is not in the tree the approval names.
    #[error("that child is not attached to the tree the approval names")]
    ChildNotAttached,
    /// Walking up from the child came back to a session already on the way.
    #[error("that child's ancestry comes back to where it started")]
    RelationshipCycle,
    /// The chain of parents is longer than the runtime will walk.
    #[error("that child's ancestry is deeper than trogonai will walk")]
    GraphTooDeep,
    /// The record will not hold what this is asking.
    #[error("the record cannot hold that request")]
    InvalidRequest,
    /// Something else already stands under that request's name.
    #[error("another request already stands under that name")]
    RequestConflict,
    /// It has already been answered, or nobody can answer it any more.
    #[error("that request has already been settled")]
    RequestResolved,
    /// Another writer holds one of the records this needs.
    #[error("another writer holds a record this needs")]
    LockBusy,
    /// This machine cannot take the lock the records need.
    #[error("this machine does not support locking these records")]
    LockUnsupported,
    /// The store would not answer.
    #[error("the durable store is unavailable")]
    StoreUnavailable,
    /// Whether the write landed is not known.
    #[error("whether the write landed is not known")]
    CommitIndeterminate,
    /// There is no room left to write it down.
    #[error("the record has no room left for that")]
    CapacityExceeded,
}

impl DurableError {
    /// The stable failure name exposed to callers.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::ChildNotAttached => "ChildNotAttached",
            Self::RelationshipCycle => "RelationshipCycle",
            Self::GraphTooDeep => "GraphTooDeep",
            Self::InvalidRequest => "InvalidRequest",
            Self::RequestConflict => "RequestConflict",
            Self::RequestResolved => "RequestResolved",
            Self::LockBusy => "LockBusy",
            Self::LockUnsupported => "LockUnsupported",
            Self::StoreUnavailable => "StoreUnavailable",
            Self::CommitIndeterminate => "CommitIndeterminate",
            Self::CapacityExceeded => "CapacityExceeded",
        }
    }
}

impl From<DurableError> for PersistenceError {
    fn from(error: DurableError) -> Self {
        match error {
            DurableError::CapacityExceeded => Self::CapacityExceeded,
            DurableError::ChildNotAttached
            | DurableError::RelationshipCycle
            | DurableError::GraphTooDeep
            | DurableError::InvalidRequest
            | DurableError::RequestConflict
            | DurableError::RequestResolved
            | DurableError::LockBusy
            | DurableError::LockUnsupported
            | DurableError::StoreUnavailable
            | DurableError::CommitIndeterminate => Self::CommitFailed,
        }
    }
}

impl From<SubagentControlError> for DurableError {
    fn from(error: SubagentControlError) -> Self {
        match error {
            SubagentControlError::Open(trogonai_harness_session::log::SessionOpenError::NotFound)
            | SubagentControlError::Candidate(_) => Self::ChildNotAttached,
            _ => Self::StoreUnavailable,
        }
    }
}

impl From<control_store::LoadError> for DurableError {
    fn from(error: control_store::LoadError) -> Self {
        match error {
            control_store::LoadError::NotFound => Self::ChildNotAttached,
            control_store::LoadError::Invalid | control_store::LoadError::UnsupportedSchema(_) => Self::InvalidRequest,
            control_store::LoadError::TooLarge | control_store::LoadError::Child(_) => Self::StoreUnavailable,
        }
    }
}

impl From<control_store::SaveError> for DurableError {
    fn from(error: control_store::SaveError) -> Self {
        match error {
            control_store::SaveError::Child(
                trogonai_harness_session::child_store::ChildStoreError::CommitIndeterminate,
            ) => Self::CommitIndeterminate,
            control_store::SaveError::IdentityMismatch => Self::InvalidRequest,
            _ => Self::StoreUnavailable,
        }
    }
}

impl From<communication_store::LoadError> for DurableError {
    fn from(error: communication_store::LoadError) -> Self {
        match error {
            communication_store::LoadError::NotFound
            | communication_store::LoadError::Invalid
            | communication_store::LoadError::UnsupportedSchema(_) => Self::InvalidRequest,
            communication_store::LoadError::TooLarge | communication_store::LoadError::Child(_) => {
                Self::StoreUnavailable
            }
        }
    }
}

impl From<communication_store::SaveError> for DurableError {
    fn from(error: communication_store::SaveError) -> Self {
        match error {
            communication_store::SaveError::Child(
                trogonai_harness_session::child_store::ChildStoreError::CommitIndeterminate,
            ) => Self::CommitIndeterminate,
            communication_store::SaveError::CapacityExceeded => Self::CapacityExceeded,
            communication_store::SaveError::IdentityMismatch | communication_store::SaveError::Invalid => {
                Self::InvalidRequest
            }
            communication_store::SaveError::TooLarge | communication_store::SaveError::Child(_) => {
                Self::StoreUnavailable
            }
        }
    }
}

impl From<communication_store::LockError> for DurableError {
    fn from(error: communication_store::LockError) -> Self {
        match error {
            communication_store::LockError::Busy => Self::LockBusy,
            communication_store::LockError::Unsupported => Self::LockUnsupported,
            communication_store::LockError::Child(_) => Self::StoreUnavailable,
        }
    }
}

impl From<MutationError> for DurableError {
    fn from(error: MutationError) -> Self {
        match error {
            MutationError::ApprovalConflict => Self::RequestConflict,
            MutationError::CapacityExceeded => Self::CapacityExceeded,
            MutationError::InvalidDelivery
            | MutationError::GenerationExhausted
            | MutationError::SequenceExhausted
            | MutationError::TooManyConsumers
            | MutationError::TooManyRetentionTargets
            | MutationError::InvalidCursor
            | MutationError::StaleCursor
            | MutationError::InvalidNotification
            | MutationError::UndeclaredMilestone
            | MutationError::DuplicateMilestone
            | MutationError::InvalidApproval
            | MutationError::AuthorityExhausted
            | MutationError::ReplayExpired => Self::InvalidRequest,
        }
    }
}

impl From<crate::scheduler_persistence::RoutingReadError> for DurableError {
    fn from(error: crate::scheduler_persistence::RoutingReadError) -> Self {
        match error {
            crate::scheduler_persistence::RoutingReadError::Open(error) => error.into(),
            crate::scheduler_persistence::RoutingReadError::Load(error) => error.into(),
        }
    }
}

impl From<ManagerError> for DurableError {
    fn from(error: ManagerError) -> Self {
        match error {
            ManagerError::LockBusy => Self::LockBusy,
            ManagerError::LockUnsupported => Self::LockUnsupported,
            ManagerError::CommitIndeterminate => Self::CommitIndeterminate,
            ManagerError::CapacityExceeded => Self::CapacityExceeded,
            ManagerError::SessionNotFound | ManagerError::StoreUnavailable => Self::StoreUnavailable,
            _ => Self::InvalidRequest,
        }
    }
}

impl From<GenerationExhaustedError> for DurableError {
    fn from(_error: GenerationExhaustedError) -> Self {
        Self::InvalidRequest
    }
}

/// What a relationship change still has to do once its approval is answered.
///
/// Read back rather than remembered, because the turn that asked for the change
/// may be gone by the time somebody answers: the record is the only thing that
/// still knows what was proposed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationshipContinuation {
    /// The child whose parent would change.
    pub child_id: SessionId,
    /// The session at the top of that child's tree.
    pub root_id: SessionId,
    /// What was proposed.
    pub action: RelationshipAction,
    /// The session that would become the parent.
    pub prospective_parent_id: SessionId,
    /// The operation that proposed it.
    pub operation_id: OperationId,
    /// Where the approval has got to.
    pub status: ApprovalStatus,
}

/// Whether the first session in an ancestry walk must already have a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FirstRecord {
    /// It must: the walk starts at a child that is supposed to be attached.
    Required,
    /// It need not: the walk starts at a session that may not be a child yet.
    Optional,
}

/// One session in a locked ancestry, and what holds it there.
struct Locked<'a> {
    /// Whose records these are.
    id: SessionId,
    transaction: Box<dyn SchedulerTransaction + 'a>,
}

/// Every session in one child's ancestry, locked at once.
struct LockedChain<'a> {
    items: Vec<Locked<'a>>,
}

impl<'a> LockedChain<'a> {
    /// Locks the ancestry of a child that is already attached.
    async fn acquire(
        sessions: &'a dyn SchedulerPersistence,
        host: &SessionHost<'_>,
        child_id: &SessionId,
    ) -> Result<Self, DurableError> {
        let ids = discover_chain(sessions, child_id).await?;
        Self::lock_all(sessions, host, ids).await
    }

    /// Locks the ancestry a proposed parent would give the child, and the child.
    ///
    /// The walk starts at the prospective parent rather than the child, because
    /// the child may have no parent at all yet, and the chain that has to hold
    /// still is the one the change would create.
    async fn acquire_relationship(
        sessions: &'a dyn SchedulerPersistence,
        host: &SessionHost<'_>,
        child_id: &SessionId,
        prospective_parent_id: &SessionId,
    ) -> Result<Self, DurableError> {
        let mut ids = discover_chain_from(sessions, prospective_parent_id, FirstRecord::Optional).await?;
        if !ids.iter().any(|id| id == child_id) {
            ids.push(child_id.clone());
        }
        Self::lock_all(sessions, host, ids).await
    }

    /// Takes every lock, in the one order every writer takes them in.
    async fn lock_all(
        sessions: &'a dyn SchedulerPersistence,
        host: &SessionHost<'_>,
        mut ids: Vec<SessionId>,
    ) -> Result<Self, DurableError> {
        ids.sort();
        let mut items = Vec::with_capacity(ids.len());
        for id in ids {
            items.push(Locked {
                id: id.clone(),
                transaction: sessions.lock(host, &id).await?,
            });
        }
        Ok(Self { items })
    }

    /// Walks up from `child_id` with every lock held, and checks where it ends.
    async fn validate(&mut self, child_id: &SessionId, expected_root_id: &SessionId) -> Result<(), DurableError> {
        let mut current = child_id.clone();
        for _ in 0..self.items.len() {
            let record = self.control(&current)?.load_optional().await?;
            if let Some(parent_id) = record.and_then(|record| record.parent_id) {
                current = parent_id;
                continue;
            }
            if current != *expected_root_id {
                return Err(DurableError::ChildNotAttached);
            }
            return Ok(());
        }
        Err(DurableError::GraphTooDeep)
    }

    /// The control record of one locked session.
    fn control(&mut self, id: &SessionId) -> Result<&mut dyn ControlRecords, DurableError> {
        Ok(self
            .find(id)
            .ok_or(DurableError::ChildNotAttached)?
            .transaction
            .control())
    }
    fn communication(&mut self, id: &SessionId) -> Result<&mut dyn LedgerRecords, DurableError> {
        Ok(self
            .find(id)
            .ok_or(DurableError::ChildNotAttached)?
            .transaction
            .ledger())
    }
    fn find(&mut self, id: &SessionId) -> Option<&mut Locked<'a>> {
        self.items.iter_mut().find(|item| &item.id == id)
    }
}

/// The durable half of the approval registry.
pub struct DurableRegistry<'call> {
    sessions: &'call dyn SchedulerPersistence,
    host: &'call SessionHost<'call>,
}

impl std::fmt::Debug for DurableRegistry<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DurableRegistry").finish_non_exhaustive()
    }
}

enum AnswerRoute {
    Direct,
    Application,
    ReviewedWorker,
}

impl<'call> DurableRegistry<'call> {
    /// Writes approvals into the records under `sessions`.
    #[must_use]
    pub fn new(sessions: &'call dyn SchedulerPersistence, host: &'call SessionHost<'call>) -> Self {
        Self { sessions, host }
    }

    /// Construct with the embedding's scoped scheduler authority.
    #[must_use]
    pub const fn with_persistence(sessions: &'call dyn SchedulerPersistence, host: &'call SessionHost<'call>) -> Self {
        Self { sessions, host }
    }

    /// Writes down one approval that is now waiting on somebody.
    ///
    /// # Errors
    ///
    /// [`DurableError::ChildNotAttached`] when the child is not in the tree the
    /// approval names, [`DurableError::InvalidRequest`] when the child is not in
    /// a state that can ask for one, [`DurableError::RequestConflict`] when
    /// something else already stands under that name, and otherwise whatever the
    /// records refused with.
    pub async fn register(&self, approval: PersistedApproval<'_>) -> Result<(), DurableError> {
        let input = approval.input;
        let prospective_parent = input
            .subject
            .relationship()
            .map(|relationship| relationship.prospective_parent_id().clone());
        let mut chain = match &prospective_parent {
            Some(parent_id) => {
                LockedChain::acquire_relationship(self.sessions, self.host, &input.child_id, parent_id).await?
            }
            None => LockedChain::acquire(self.sessions, self.host, &input.child_id).await?,
        };
        chain
            .validate(prospective_parent.as_ref().unwrap_or(&input.child_id), &input.root_id)
            .await?;
        let record = chain.control(&input.child_id)?.load_optional().await?;
        if let Some(record) = &record
            && matches!(
                record.state,
                State::Archived | State::Cancelled | State::Completed | State::Failed
            )
        {
            return Err(DurableError::InvalidRequest);
        }
        if let ApprovalSubject::Tool { work_id, .. } = &input.subject {
            let record = record.as_ref().ok_or(DurableError::InvalidRequest)?;
            if record.parent_id.is_none() || !work_is_active(&record.queue, work_id) {
                return Err(DurableError::InvalidRequest);
            }
        }
        let mut ledger = load_or_init(chain.communication(&input.child_id)?, &input.child_id).await?;
        ledger.register_approval(input.clone())?;
        let delivery = {
            let stored = ledger.find_approval(&input.id).ok_or(DurableError::InvalidRequest)?;
            DeliveryInput {
                id: stored.id.clone(),
                source_id: stored.child_id.clone(),
                target_id: stored.root_id.clone(),
                work_id: stored.subject.work_id().cloned(),
                operation_id: Some(stored.id.clone()),
                operation_identity_admitted: approval.operation_identity_admitted,
                timestamp_ms: stored.created_at_ms,
                payload: DeliveryPayload::Approval(stored.label.clone()),
            }
        };
        ledger.append_delivery(delivery)?;
        let filed = chain
            .communication(&input.child_id)?
            .save(&ledger)
            .await
            .map_err(DurableError::from);
        if let Err(error) = filed {
            if error != DurableError::CommitIndeterminate {
                return Err(error);
            }
            let observed = chain
                .communication(&input.child_id)?
                .load()
                .await
                .map_err(|_| DurableError::CommitIndeterminate)?;
            let landed = observed
                .approvals()
                .iter()
                .find(|approval| approval.id == input.id)
                .ok_or(DurableError::CommitIndeterminate)?;
            if landed.identity_fingerprint != input.identity_fingerprint() {
                return Err(DurableError::CommitIndeterminate);
            }
        }
        Ok(())
    }

    /// Writes down the answer somebody gave, and lets the blocked turn go on.
    ///
    /// Everything the registry checked in memory is checked again here against
    /// the records, because the registry's copy is one process's and this is not:
    /// the child may have been detached, cancelled or answered by somebody else
    /// since it was asked.
    ///
    /// # Errors
    ///
    /// [`DurableError::RequestConflict`] when the stored approval is not the one
    /// that was answered, [`DurableError::RequestResolved`] when nobody can
    /// answer it any more, and otherwise whatever the records refused with.
    pub async fn commit_response(
        &self,
        response: &ApprovalResponse,
        identity_fingerprint: IdentityFingerprint,
    ) -> Result<(), DurableError> {
        self.commit_answer(response, identity_fingerprint, AnswerRoute::Direct)
            .await
    }

    /// Validate the client's answer before it forwards the same choice to the waiting worker.
    /// A guarded Always stays pending until the worker checks the host policy. All other
    /// answers commit before delivery.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::commit_response`] and refuses settled offers.
    pub async fn prepare_application_response(
        &self,
        response: &ApprovalResponse,
        identity_fingerprint: IdentityFingerprint,
    ) -> Result<(), DurableError> {
        self.commit_answer(response, identity_fingerprint, AnswerRoute::Application)
            .await
    }

    async fn commit_answer(
        &self,
        response: &ApprovalResponse,
        identity_fingerprint: IdentityFingerprint,
        route: AnswerRoute,
    ) -> Result<(), DurableError> {
        let prospective_parent = self
            .load_approval_routing(&response.child_id, &response.request_id)
            .await?;
        let mut chain = match &prospective_parent {
            Some(parent_id) => {
                LockedChain::acquire_relationship(self.sessions, self.host, &response.child_id, parent_id).await?
            }
            None => LockedChain::acquire(self.sessions, self.host, &response.child_id).await?,
        };
        let mut record = chain.control(&response.child_id)?.load_optional().await?;
        let mut ledger = chain.communication(&response.child_id)?.load().await?;
        let stored = ledger
            .find_approval(&response.request_id)
            .ok_or(DurableError::InvalidRequest)?;
        if stored.identity_fingerprint != identity_fingerprint {
            return Err(DurableError::RequestConflict);
        }
        let root_id = stored.root_id.clone();
        let kind = stored.kind();
        let approved_parent = stored
            .subject
            .relationship()
            .map(|relationship| relationship.prospective_parent_id().clone());
        let work_id = stored.subject.work_id().cloned();
        let grants = stored.subject.admission_grants().cloned().unwrap_or_default();
        let replay = approval_response_matches(stored, response);
        let proposed = (stored.status() == ApprovalStatus::Pending).then(|| {
            stored.decide(
                response,
                ApprovalContext {
                    attached: true,
                    child_cancelled: false,
                    child_closed: false,
                },
            )
        });
        chain
            .validate(approved_parent.as_ref().unwrap_or(&response.child_id), &root_id)
            .await?;
        let work_valid = match (&work_id, &record) {
            (Some(work_id), Some(record)) => work_is_active(&record.queue, work_id),
            (Some(_), None) => false,
            (None, _) => true,
        };
        let attachment_valid =
            kind == ApprovalKind::Relationship || record.as_ref().is_some_and(|held| held.parent_id.is_some());
        let child_settled = record.as_ref().map_or(kind != ApprovalKind::Relationship, |held| {
            matches!(held.state, State::Cancelled | State::Archived)
        });
        if !work_valid || child_settled || !attachment_valid {
            return Err(DurableError::RequestResolved);
        }
        if proposed.is_none() && (!replay || matches!(route, AnswerRoute::Application)) {
            return Err(DurableError::RequestResolved);
        }
        if matches!(proposed, Some(ApprovalDecision::Reject(_))) {
            return Err(DurableError::RequestResolved);
        }
        if proposed == Some(ApprovalDecision::AcceptAlways) {
            if stored.subject.requires_grant_review() {
                match route {
                    AnswerRoute::Application => return Ok(()),
                    AnswerRoute::Direct => return Err(DurableError::InvalidRequest),
                    AnswerRoute::ReviewedWorker => {}
                }
            }
            let mut root_ledger = load_or_init(chain.communication(&root_id)?, &root_id).await?;
            root_ledger.apply_always_grants(&grants)?;
            chain.communication(&root_id)?.save(&root_ledger).await?;
            trace_log!(
                self.host.tracer,
                TRACE_SCOPE,
                "approval grant committed request_id={} child_id={} outcome=grant_before_wake",
                trace_id(response.request_id.as_str()),
                trace_id(response.child_id.as_str())
            );
        }
        if let Some(decision) = proposed {
            ledger.apply_approval_decision(&response.request_id, decision, response.timestamp_ms)?;
            chain.communication(&response.child_id)?.save(&ledger).await?;
            trace_log!(
                self.host.tracer,
                TRACE_SCOPE,
                "approval response committed request_id={} child_id={} outcome={}",
                trace_id(response.request_id.as_str()),
                trace_id(response.child_id.as_str()),
                answer_label(response.decision)
            );
        }
        if let Some(work_id) = &work_id {
            let held = record.as_mut().ok_or(DurableError::InvalidRequest)?;
            match work_events::resume_approval(held, work_id, response.timestamp_ms)? {
                ApprovalTransition::Changed => {
                    chain.control(&response.child_id)?.save(held).await?;
                }
                ApprovalTransition::AlreadyInState => {}
                ApprovalTransition::CancellationWon | ApprovalTransition::StaleWork => {
                    return Err(DurableError::RequestResolved);
                }
            }
        }
        Ok(())
    }

    /// What a relationship change still has to do, read back from the record.
    ///
    /// # Errors
    ///
    /// [`DurableError::InvalidRequest`] when no relationship approval of that
    /// name belongs to that child, and otherwise whatever the record refused
    /// with.
    pub async fn load_relationship_continuation(
        &self,
        child_id: &SessionId,
        request_id: &OperationId,
    ) -> Result<RelationshipContinuation, DurableError> {
        let mut ledger = self.sessions.read_ledger(child_id).await?;
        let approval = ledger.find_approval(request_id).ok_or(DurableError::InvalidRequest)?;
        if approval.child_id != *child_id {
            return Err(DurableError::InvalidRequest);
        }
        let ApprovalSubject::Relationship(relationship) = &approval.subject else {
            return Err(DurableError::InvalidRequest);
        };
        Ok(RelationshipContinuation {
            child_id: approval.child_id.clone(),
            root_id: approval.root_id.clone(),
            action: relationship.action(),
            prospective_parent_id: relationship.prospective_parent_id().clone(),
            operation_id: relationship.operation_id().clone(),
            status: approval.resolution.status(),
        })
    }

    /// Retires an approval nobody is going to answer.
    ///
    /// One record and one lock rather than the whole chain: retiring an approval
    /// changes nothing outside the child it belongs to.
    ///
    /// # Errors
    ///
    /// [`DurableError::InvalidRequest`] when no approval of that name belongs to
    /// that child, [`DurableError::RequestResolved`] when it has already been
    /// answered, and otherwise whatever the record refused with.
    pub async fn invalidate(
        &self,
        request_id: &OperationId,
        child_id: &SessionId,
        invalidation: Invalidation,
        timestamp_ms: UnixMillis,
    ) -> Result<(), DurableError> {
        let mut transaction = self.sessions.lock(self.host, child_id).await?;
        let store = transaction.ledger();
        let mut ledger = store.load().await?;
        let approval = ledger.find_approval(request_id).ok_or(DurableError::InvalidRequest)?;
        if approval.child_id != *child_id {
            return Err(DurableError::InvalidRequest);
        }
        let status = approval.resolution.status();
        let kind = approval.kind();
        if status == invalidation.status().status() {
            return Ok(());
        }
        let terminalizes_relationship = kind == ApprovalKind::Relationship
            && status == ApprovalStatus::AllowedOnce
            && invalidation == Invalidation::Stale;
        if status != ApprovalStatus::Pending && !terminalizes_relationship {
            return Err(DurableError::RequestResolved);
        }
        ledger.invalidate_approval(request_id, invalidation, timestamp_ms)?;
        store.save(&ledger).await?;
        Ok(())
    }

    /// The prospective parent one approval's chain has to include, if any.
    ///
    /// Read before anything is locked, because which sessions to lock is the one
    /// thing that cannot be decided with the locks already held.
    async fn load_approval_routing(
        &self,
        child_id: &SessionId,
        request_id: &OperationId,
    ) -> Result<Option<SessionId>, DurableError> {
        let mut ledger = self.sessions.read_ledger(child_id).await?;
        let approval = ledger.find_approval(request_id).ok_or(DurableError::InvalidRequest)?;
        Ok(approval
            .subject
            .relationship()
            .map(|relationship| relationship.prospective_parent_id().clone()))
    }
}

#[async_trait::async_trait(?Send)]
impl ApprovalPersistence for DurableRegistry<'_> {
    async fn register(&self, approval: PersistedApproval<'_>) -> Result<(), PersistenceError> {
        Ok(DurableRegistry::register(self, approval).await?)
    }

    async fn commit_response(
        &self,
        response: &ApprovalResponse,
        identity_fingerprint: IdentityFingerprint,
    ) -> Result<(), PersistenceError> {
        Ok(DurableRegistry::commit_response(self, response, identity_fingerprint).await?)
    }

    async fn commit_worker_response(&self, checked: WorkerResponse<'_>) -> Result<(), PersistenceError> {
        Ok(self
            .commit_answer(checked.response, checked.identity, AnswerRoute::ReviewedWorker)
            .await?)
    }

    async fn invalidate(
        &self,
        request_id: &OperationId,
        child_id: &SessionId,
        invalidation: Invalidation,
        timestamp_ms: UnixMillis,
    ) -> Result<(), PersistenceError> {
        Ok(DurableRegistry::invalidate(self, request_id, child_id, invalidation, timestamp_ms).await?)
    }
}

/// Every session from a child up to the root of its tree, the child included.
async fn discover_chain(
    sessions: &dyn SchedulerPersistence,
    child_id: &SessionId,
) -> Result<Vec<SessionId>, DurableError> {
    discover_chain_from(sessions, child_id, FirstRecord::Required).await
}

/// The same walk, from a session that may not be anybody's child yet.
async fn discover_chain_from(
    sessions: &dyn SchedulerPersistence,
    child_id: &SessionId,
    first_record: FirstRecord,
) -> Result<Vec<SessionId>, DurableError> {
    let mut ids: Vec<SessionId> = Vec::new();
    let mut current = child_id.clone();
    for depth in 0..MAX_ANCESTRY_DEPTH {
        if ids.contains(&current) {
            return Err(DurableError::RelationshipCycle);
        }
        ids.push(current.clone());
        let record = sessions.read_control(&current).await?;
        match record {
            Some(record) => {
                if let Some(parent_id) = record.parent_id {
                    current = parent_id;
                    continue;
                }
            }
            None if depth == 0 && first_record == FirstRecord::Required => {
                return Err(DurableError::ChildNotAttached);
            }
            None => {}
        }
        return Ok(ids);
    }
    Err(DurableError::GraphTooDeep)
}

/// Whether the turn an approval is blocking could still reach the call.
fn work_is_active(queue: &[QueuedMessage], work_id: &OperationId) -> bool {
    queue
        .iter()
        .find(|work| &work.id == work_id)
        .is_some_and(|work| matches!(work.status, QueueStatus::Running | QueueStatus::AwaitingApproval))
}

/// Whether an answer is the one already written down.
///
/// [`trogonai_harness_permissions::PromptAnswer`] carries only what a person can send, so those
/// two arms have no producer here.
fn approval_response_matches(approval: &Approval, response: &ApprovalResponse) -> bool {
    if approval.id != response.request_id || approval.child_id != response.child_id {
        return false;
    }
    approval.resolution.status() == answered_as(response.decision)
}

/// The status an answer leaves an approval in.
const fn answered_as(decision: trogonai_harness_permissions::PromptAnswer) -> ApprovalStatus {
    match decision {
        trogonai_harness_permissions::PromptAnswer::Once => ApprovalStatus::AllowedOnce,
        trogonai_harness_permissions::PromptAnswer::Always => ApprovalStatus::AllowedAlways,
        trogonai_harness_permissions::PromptAnswer::Deny => ApprovalStatus::Denied,
    }
}

/// The child's ledger, or a fresh one when it has never had traffic.
async fn load_or_init(store: &mut dyn LedgerRecords, session_id: &SessionId) -> Result<Ledger, DurableError> {
    Ok(store
        .load_optional()
        .await?
        .unwrap_or_else(|| Ledger::new(session_id.clone())))
}

#[cfg(test)]
mod tests;
