//! The effectful shell around one child's communication record.
//!
//! Everything in [`crate::communication`] is a reduction: it reads no clock,
//! opens no file, and takes no lock. This is the part that does. Every method
//! here is the same four steps in the same order: open the branch, take the
//! lock, load the record or start an empty one, apply one reduction, and save
//! what came back. Nothing here decides anything the record could have decided
//! for itself.
//!
//! Reading is locked too, and locked wider than it looks. A page is answered
//! only while every control record between the reader and the child it is
//! reading about is held, in a fixed order, by this same thread. That is what
//! makes a page and the relationship it was authorized under agree: a parent
//! cannot be reparented out from under a read that has already begun, and two
//! readers walking the same chain cannot take its locks in opposite orders.

use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_session::log::SessionOpenError;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::subagent_control::SubagentControlError;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::time::UnixMillis;

use crate::communication::{
    AppendResult, BoundaryDecision, ConsumerId, DeliveryInput, DeliveryPayload, Invalidation, Ledger, MutationError,
    Page, PageLimit, ParentAcknowledgement, ParentDeliveryState, ParentPage, PollDecision, RenderError, TerminalState,
    render_trusted_context, stable_delivery_id, stable_interval_delivery_id,
};
use crate::communication_store;
use crate::control_store::{self, Record};
use crate::event::{Event, EventKind};
use crate::lifecycle::State;
use crate::name::OperationId;
use crate::notification::NotificationPolicy;
use crate::queue::{QueueStatus, QueuedMessage};
use crate::scheduler_persistence::{NativeSchedulerPersistence, SchedulerPersistence, SchedulerTransaction};

mod constants;

use constants::{MAX_ANCESTRY_DEPTH, TRACE_SCOPE};

/// What the communication boundary refused, or could not reach.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// There is no such session.
    #[error("there is no such session")]
    SessionNotFound,
    /// That is not something this boundary will do.
    #[error("that is not something this boundary will do")]
    InvalidRequest,
    /// Somebody else is writing the record.
    #[error("another writer holds this child's record")]
    LockBusy,
    /// This machine cannot take the lock the record needs.
    #[error("this machine does not support locking the record")]
    LockUnsupported,
    /// The store could not be reached.
    #[error("this child's record could not be reached")]
    StoreUnavailable,
    /// What is stored is not a record the runtime wrote.
    #[error("that is not a record trogonai wrote")]
    InvalidRecord,
    /// The write may or may not have landed.
    #[error("the write may or may not have landed")]
    CommitIndeterminate,
    /// The record has no room left for that.
    #[error("this record has no room left for that")]
    CapacityExceeded,
    /// What the cursor was pointing at is gone.
    #[error("what that cursor was pointing at is gone")]
    StaleCursor,
    /// The deliveries would not fit in one block of trusted context.
    #[error("those deliveries would not fit in one block of trusted context")]
    ContextTooLarge,
    /// The operation is older than the replay this record still admits.
    #[error("that operation is too old to be replayed")]
    OperationReplayExpired,
}

impl Error {
    /// What a trace line calls this refusal.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::SessionNotFound => "SessionNotFound",
            Self::InvalidRequest => "InvalidRequest",
            Self::LockBusy => "LockBusy",
            Self::LockUnsupported => "LockUnsupported",
            Self::StoreUnavailable => "StoreUnavailable",
            Self::InvalidRecord => "InvalidRecord",
            Self::CommitIndeterminate => "CommitIndeterminate",
            Self::CapacityExceeded => "CapacityExceeded",
            Self::StaleCursor => "StaleCursor",
            Self::ContextTooLarge => "ContextTooLarge",
            Self::OperationReplayExpired => "OperationReplayExpired",
        }
    }
}

impl From<SubagentControlError> for Error {
    fn from(error: SubagentControlError) -> Self {
        match error {
            SubagentControlError::Open(SessionOpenError::NotFound) | SubagentControlError::Candidate(_) => {
                Self::SessionNotFound
            }
            SubagentControlError::Open(_)
            | SubagentControlError::ChildStore(_)
            | SubagentControlError::StoreUnavailable => Self::StoreUnavailable,
        }
    }
}

impl From<communication_store::LockError> for Error {
    fn from(error: communication_store::LockError) -> Self {
        match error {
            communication_store::LockError::Busy => Self::LockBusy,
            communication_store::LockError::Unsupported => Self::LockUnsupported,
            communication_store::LockError::Child(_) => Self::StoreUnavailable,
        }
    }
}

impl From<control_store::LockError> for Error {
    fn from(error: control_store::LockError) -> Self {
        match error {
            control_store::LockError::Busy => Self::LockBusy,
            control_store::LockError::Unsupported => Self::LockUnsupported,
            control_store::LockError::Child(_) => Self::StoreUnavailable,
        }
    }
}

impl From<control_store::LoadError> for Error {
    fn from(error: control_store::LoadError) -> Self {
        match error {
            control_store::LoadError::NotFound => Self::InvalidRequest,
            control_store::LoadError::Invalid
            | control_store::LoadError::UnsupportedSchema(_)
            | control_store::LoadError::TooLarge => Self::InvalidRecord,
            control_store::LoadError::Child(_) => Self::StoreUnavailable,
        }
    }
}

impl From<communication_store::LoadError> for Error {
    fn from(error: communication_store::LoadError) -> Self {
        match error {
            communication_store::LoadError::Invalid | communication_store::LoadError::UnsupportedSchema(_) => {
                Self::InvalidRecord
            }
            communication_store::LoadError::NotFound
            | communication_store::LoadError::TooLarge
            | communication_store::LoadError::Child(_) => Self::StoreUnavailable,
        }
    }
}

impl From<communication_store::SaveError> for Error {
    fn from(error: communication_store::SaveError) -> Self {
        match error {
            communication_store::SaveError::CapacityExceeded => Self::CapacityExceeded,
            communication_store::SaveError::Invalid | communication_store::SaveError::IdentityMismatch => {
                Self::InvalidRecord
            }
            communication_store::SaveError::Child(
                trogonai_harness_session::child_store::ChildStoreError::CommitIndeterminate,
            ) => Self::CommitIndeterminate,
            communication_store::SaveError::TooLarge | communication_store::SaveError::Child(_) => {
                Self::StoreUnavailable
            }
        }
    }
}

impl From<MutationError> for Error {
    fn from(error: MutationError) -> Self {
        match error {
            MutationError::StaleCursor => Self::StaleCursor,
            MutationError::ReplayExpired => Self::OperationReplayExpired,
            MutationError::CapacityExceeded => Self::CapacityExceeded,
            MutationError::InvalidDelivery
            | MutationError::GenerationExhausted
            | MutationError::SequenceExhausted
            | MutationError::TooManyConsumers
            | MutationError::TooManyRetentionTargets
            | MutationError::InvalidCursor
            | MutationError::InvalidNotification
            | MutationError::UndeclaredMilestone
            | MutationError::DuplicateMilestone
            | MutationError::InvalidApproval
            | MutationError::ApprovalConflict
            | MutationError::AuthorityExhausted => Self::InvalidRequest,
        }
    }
}

impl From<RenderError> for Error {
    fn from(_: RenderError) -> Self {
        Self::ContextTooLarge
    }
}

/// What a parent turn should do with what its child has said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundaryProjection {
    /// Hold it until the parent is between turns.
    Wait,
    /// Put this block of trusted context in, and acknowledge it once it is in.
    Inject {
        /// What goes in.
        context: String,
        /// Which revision of the record it was read from.
        generation: u64,
        /// What acknowledging it says.
        acknowledgement: ParentAcknowledgement,
    },
}

/// What one turn of the reporting clock came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollOutcome {
    /// Nothing is reporting on this work.
    Inactive,
    /// Nothing is due yet; the next report is due then.
    Pending(UnixMillis),
    /// A report went in.
    Emitted {
        /// How many turns of the clock that one report stands for.
        coalesced_ticks: u32,
        /// When the next one is due, while reports are still running.
        next_check_ms: Option<UnixMillis>,
    },
    /// The run of reports has ended.
    Stopped,
}

/// Who is reading whose deliveries, out of whose record.
#[derive(Debug, Clone, Copy)]
pub struct DeliveryRoute<'route> {
    /// Whose record holds the deliveries.
    pub owner_session_id: &'route SessionId,
    /// Which reader is asking.
    pub consumer_id: &'route ConsumerId,
    /// Whose deliveries are being read.
    pub target_session_id: &'route SessionId,
}

/// The durable owner of one child's communication record.
///
/// It never opens a transcript writer, and every mutation is made under the
/// child's control lock.
pub struct Manager<'sessions> {
    /// The sessions whose subagent branches this reaches.
    persistence: Persistence<'sessions>,
}

enum Persistence<'a> {
    Native(NativeSchedulerPersistence<'a>),
    Injected(&'a dyn SchedulerPersistence),
}
impl Persistence<'_> {
    fn backend(&self) -> &dyn SchedulerPersistence {
        match self {
            Self::Native(native) => native,
            Self::Injected(backend) => *backend,
        }
    }
}

impl<'sessions> Manager<'sessions> {
    /// The manager over these sessions.
    #[must_use]
    pub const fn new(sessions: &'sessions SessionStore) -> Self {
        Self {
            persistence: Persistence::Native(NativeSchedulerPersistence::new(sessions)),
        }
    }

    /// Construct over host-scoped injected persistence.
    #[must_use]
    pub const fn with_persistence(persistence: &'sessions dyn SchedulerPersistence) -> Self {
        Self {
            persistence: Persistence::Injected(persistence),
        }
    }

    /// Writes one delivery into its owner's record.
    ///
    /// A delivery already in the record is answered with where it sits and
    /// nothing is written.
    ///
    /// # Errors
    ///
    /// [`Error`] naming what the branch, the lock, the record or the reduction
    /// refused.
    pub async fn publish(
        &self,
        host: &SessionHost<'_>,
        owner_session_id: &SessionId,
        input: DeliveryInput,
    ) -> Result<AppendResult, Error> {
        let mut transaction = self.persistence.backend().lock(host, owner_session_id).await?;
        let store = transaction.ledger();
        let mut ledger = load_or_init(store, owner_session_id).await?;
        let result = ledger.append_delivery(input)?;
        if matches!(result, AppendResult::Duplicate(_)) {
            return Ok(result);
        }
        store.save(&ledger).await?;
        Ok(result)
    }

    /// A page of what one target has produced, read under the relationship
    /// locks that authorize reading it.
    ///
    /// The reader's cursor is not advanced: the caller acknowledges the page
    /// once it has done something with it.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidRequest`] when the reader has no authority over the
    /// target, and otherwise whatever the branch, the locks or the record
    /// refused.
    pub async fn page(
        &self,
        host: &SessionHost<'_>,
        route: DeliveryRoute<'_>,
        expected_generation: Option<u64>,
        limit: PageLimit,
    ) -> Result<Page, Error> {
        let mut locked = AuthorizedLocks::acquire(self.persistence.backend(), host, route).await?;
        let Some(owner) = locked.find(route.owner_session_id) else {
            return Err(Error::InvalidRequest);
        };
        let store = owner.transaction.ledger();
        let Some(ledger) = store.load_optional().await? else {
            return Ok(Page {
                generation: 0,
                deliveries: Vec::new(),
                through_sequence: 0,
                has_more: false,
                retention_gap_through: None,
            });
        };
        Ok(ledger.page_for_target(route.consumer_id, route.target_session_id, expected_generation, limit)?)
    }

    /// A page of what one child has produced, rendered for a parent turn.
    ///
    /// A parent that is idle or in the middle of a turn is answered with
    /// nothing: putting a child's deliveries in anywhere else would either
    /// interrupt a turn already under way or arrive before there is a turn to
    /// hold them.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidRequest`] when the parent has no authority over the
    /// child, and otherwise whatever the branch, the locks or the record
    /// refused.
    pub async fn prepare_parent_boundary_page(
        &self,
        host: &SessionHost<'_>,
        route: DeliveryRoute<'_>,
        state: ParentDeliveryState,
        expected_generation: Option<u64>,
        limit: PageLimit,
    ) -> Result<ParentPage, Error> {
        if state.decide() == BoundaryDecision::Wait {
            return Ok(ParentPage {
                generation: expected_generation.unwrap_or(0),
                deliveries: Vec::new(),
                through_sequence: 0,
                has_more: false,
            });
        }
        let mut locked = AuthorizedLocks::acquire(self.persistence.backend(), host, route).await?;
        let Some(owner) = locked.find(route.owner_session_id) else {
            return Err(Error::InvalidRequest);
        };
        let store = owner.transaction.ledger();
        let Some(ledger) = store.load_optional().await? else {
            return Ok(ParentPage {
                generation: 0,
                deliveries: Vec::new(),
                through_sequence: 0,
                has_more: false,
            });
        };
        Ok(ledger.page_for_parent_turn(route.consumer_id, route.target_session_id, expected_generation, limit)?)
    }

    /// The one thing a parent turn should take in next, rendered as trusted
    /// context, together with what acknowledging it says.
    ///
    /// # Errors
    ///
    /// [`Error::ContextTooLarge`] when the part would not fit in one block of
    /// trusted context, and otherwise whatever
    /// [`Self::prepare_parent_boundary_page`] refused.
    pub async fn prepare_parent_boundary(
        &self,
        host: &SessionHost<'_>,
        route: DeliveryRoute<'_>,
        state: ParentDeliveryState,
        expected_generation: Option<u64>,
    ) -> Result<BoundaryProjection, Error> {
        let limit = PageLimit::new(1).expect("one part is a page somebody may ask for");
        let pending = self
            .prepare_parent_boundary_page(host, route, state, expected_generation, limit)
            .await?;
        let Some(selected) = pending.deliveries.first() else {
            return Ok(BoundaryProjection::Wait);
        };
        let acknowledgement = selected.acknowledgement();
        let context = render_trusted_context(&pending.deliveries)?;
        Ok(BoundaryProjection::Inject {
            context,
            generation: pending.generation,
            acknowledgement,
        })
    }

    /// Moves one reader's cursor over one target up to `sequence`.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidRequest`] when the reader has no authority over the
    /// target or the cursor is not one this record issued, and otherwise
    /// whatever the branch, the locks or the record refused.
    pub async fn acknowledge(
        &self,
        host: &SessionHost<'_>,
        route: DeliveryRoute<'_>,
        sequence: u64,
    ) -> Result<(), Error> {
        let mut locked = AuthorizedLocks::acquire(self.persistence.backend(), host, route).await?;
        let Some(owner) = locked.find(route.owner_session_id) else {
            return Err(Error::InvalidRequest);
        };
        let store = owner.transaction.ledger();
        let mut ledger = load_or_init(store, route.owner_session_id).await?;
        let prior_generation = ledger.generation();
        ledger.acknowledge_target(route.consumer_id, route.target_session_id, sequence)?;
        if ledger.generation() != prior_generation {
            store.save(&ledger).await?;
        }
        Ok(())
    }

    /// Records what a parent turn took in.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidRequest`] when the parent has no authority over the
    /// child or the acknowledgement is not one this record issued, and
    /// otherwise whatever the branch, the locks or the record refused.
    pub async fn acknowledge_parent_boundary(
        &self,
        host: &SessionHost<'_>,
        route: DeliveryRoute<'_>,
        acknowledgement: &ParentAcknowledgement,
    ) -> Result<(), Error> {
        let mut locked = AuthorizedLocks::acquire(self.persistence.backend(), host, route).await?;
        let Some(owner) = locked.find(route.owner_session_id) else {
            return Err(Error::InvalidRequest);
        };
        let store = owner.transaction.ledger();
        let mut ledger = load_or_init(store, route.owner_session_id).await?;
        let prior_generation = ledger.generation();
        ledger.acknowledge_parent_turn(route.consumer_id, route.target_session_id, acknowledgement)?;
        if ledger.generation() != prior_generation {
            store.save(&ledger).await?;
        }
        Ok(())
    }

    /// Writes down what somebody asked to be told about one unit of work, and
    /// answers when the first report falls due.
    ///
    /// # Errors
    ///
    /// [`Error`] naming what the branch, the lock, the record or the reduction
    /// refused.
    pub async fn capture_work_policy(
        &self,
        host: &SessionHost<'_>,
        child_id: &SessionId,
        work_id: &OperationId,
        policy: NotificationPolicy,
        started_at_ms: UnixMillis,
    ) -> Result<Option<UnixMillis>, Error> {
        let mut transaction = self.persistence.backend().lock(host, child_id).await?;
        let store = transaction.ledger();
        capture_work_policy_locked(store, child_id, work_id, policy, started_at_ms).await
    }

    /// Turns the reporting clock once for one unit of work.
    ///
    /// Only the two durable records are read: what a report is called is
    /// derived from the due time already written down, so a retry after a lost
    /// answer writes the same delivery rather than a second one. No model and
    /// no worker is touched.
    ///
    /// # Errors
    ///
    /// [`Error`] naming what the branch, the lock, either record or the
    /// reduction refused.
    pub async fn poll(
        &self,
        host: &SessionHost<'_>,
        child_id: &SessionId,
        work_id: &OperationId,
        now_ms: UnixMillis,
    ) -> Result<PollOutcome, Error> {
        let mut transaction = self.persistence.backend().lock(host, child_id).await?;
        let record = transaction.control().load().await.map_err(|_| Error::InvalidRecord)?;
        let store = transaction.ledger();
        let mut before = load_or_init(store, child_id).await?;
        if record.state == State::Archived || record.parent_id.is_none() {
            let captured = before.work_notifications().len();
            before.stop_all_work_notifications();
            before.compact_stopped_work_notifications();
            if captured != before.work_notifications().len() {
                store.save(&before).await?;
            }
            return Ok(PollOutcome::Stopped);
        }
        let policy_existed = before.find_work_notification(work_id).is_some();
        drop(before);

        reconcile_terminals_locked(store, &record, host.tracer).await?;
        let mut ledger = load_or_init(store, child_id).await?;
        let Some(queued) = find_queued_work(&record.queue, work_id) else {
            let Some(orphaned) = ledger.find_work_notification(work_id) else {
                return Ok(PollOutcome::Inactive);
            };
            orphaned.stop();
            ledger.compact_stopped_work_notifications();
            store.save(&ledger).await?;
            return Ok(PollOutcome::Stopped);
        };
        let Some(state) = notification_state(queued.status) else {
            return Ok(PollOutcome::Inactive);
        };
        let Some(work) = ledger.find_work_notification(&queued.id) else {
            return Ok(if policy_existed {
                PollOutcome::Stopped
            } else {
                PollOutcome::Inactive
            });
        };
        if work.stopped {
            ledger.compact_stopped_work_notifications();
            store.save(&ledger).await?;
            return Ok(PollOutcome::Stopped);
        }
        if work.policy.report_interval_ms.is_none() {
            return Ok(PollOutcome::Inactive);
        }
        let Some(scheduled_due_ms) = work.next_due_ms else {
            return Ok(PollOutcome::Inactive);
        };
        let decision = work.poll(state, now_ms)?;
        let polled = work.clone();
        match decision {
            PollDecision::None => {
                let next_check_ms = polled.next_check()?;
                Ok(next_check_ms.map_or(PollOutcome::Inactive, PollOutcome::Pending))
            }
            PollDecision::Stop => {
                ledger.compact_stopped_work_notifications();
                store.save(&ledger).await?;
                Ok(PollOutcome::Stopped)
            }
            PollDecision::Emit(ticks) => {
                let Some(parent_id) = record.parent_id.clone() else {
                    return Ok(PollOutcome::Inactive);
                };
                let tick_id =
                    stable_interval_delivery_id(child_id.as_str(), queued.id.as_str(), scheduled_due_ms.as_millis());
                ledger.append_delivery(DeliveryInput {
                    id: tick_id,
                    source_id: child_id.clone(),
                    target_id: parent_id,
                    work_id: Some(queued.id.clone()),
                    operation_id: None,
                    operation_identity_admitted: false,
                    timestamp_ms: now_ms,
                    payload: DeliveryPayload::Interval {
                        state,
                        coalesced_ticks: ticks,
                    },
                })?;
                let next_check_ms = polled.next_check()?;
                if next_check_ms.is_none() {
                    ledger.compact_stopped_work_notifications();
                }
                store.save(&ledger).await?;
                Ok(PollOutcome::Emitted {
                    coalesced_ticks: ticks.get(),
                    next_check_ms,
                })
            }
        }
    }

    /// Ends every run of reports for one child, under the same lock polling
    /// takes.
    ///
    /// # Errors
    ///
    /// [`Error`] naming what the branch, the lock or the record refused.
    pub async fn stop_and_compact_notifications(
        &self,
        host: &SessionHost<'_>,
        child_id: &SessionId,
    ) -> Result<(), Error> {
        let mut transaction = self.persistence.backend().lock(host, child_id).await?;
        let store = transaction.ledger();
        let Some(mut ledger) = store.load_optional().await? else {
            return Ok(());
        };
        let captured = ledger.work_notifications().len();
        ledger.stop_all_work_notifications();
        ledger.compact_stopped_work_notifications();
        if captured != ledger.work_notifications().len() {
            store.save(&ledger).await?;
        }
        Ok(())
    }
}

/// One control record held open and locked for the length of a read.
struct LockedControl<'a> {
    transaction: Box<dyn SchedulerTransaction + 'a>,
    id: SessionId,
}

/// Every control record between a reader and what it is reading about, held
/// and locked together.
///
/// The locks are taken in identifier order rather than in walk order, so two
/// readers walking overlapping chains cannot take the same two locks in
/// opposite orders and wait on each other.
struct AuthorizedLocks<'a> {
    /// The held records, in the order their locks were taken.
    items: Vec<LockedControl<'a>>,
}

impl<'a> AuthorizedLocks<'a> {
    /// Takes every lock the route needs, and refuses a route the relationships
    /// do not authorize.
    async fn acquire(
        sessions: &'a dyn SchedulerPersistence,
        host: &SessionHost<'_>,
        route: DeliveryRoute<'_>,
    ) -> Result<Self, Error> {
        let mut ids = discover_authorized_ids(sessions, route.owner_session_id, route.target_session_id).await?;
        ids.sort();
        let mut held = Self { items: Vec::new() };
        for id in ids {
            let transaction = sessions.lock(host, &id).await?;
            held.items.push(LockedControl { transaction, id });
        }
        if !held.authorizes(route.owner_session_id, route.target_session_id).await? {
            return Err(Error::InvalidRequest);
        }
        Ok(held)
    }

    /// Whether the owner reaches the target by walking up the parents that the
    /// held records name.
    async fn authorizes(&mut self, owner_id: &SessionId, target_id: &SessionId) -> Result<bool, Error> {
        let mut visited: Vec<SessionId> = Vec::new();
        let mut current = owner_id.clone();
        for _ in 0..MAX_ANCESTRY_DEPTH {
            if current == *target_id {
                return Ok(true);
            }
            if visited.contains(&current) {
                return Err(Error::InvalidRecord);
            }
            visited.push(current.clone());
            let Some(item) = self.find(&current) else {
                return Ok(false);
            };
            let record = item.transaction.control().load_optional().await?;
            let Some(parent_id) = record.and_then(|record| record.parent_id) else {
                return Ok(false);
            };
            let Some(parent) = self.find(&parent_id) else {
                return Ok(false);
            };
            current = parent.id.clone();
        }
        Err(Error::InvalidRecord)
    }

    /// The held record for that session, if it is one of the held ones.
    fn find(&mut self, id: &SessionId) -> Option<&mut LockedControl<'a>> {
        self.items.iter_mut().find(|item| item.id == *id)
    }
}

/// Every session between the owner and the target, the owner and the target
/// included.
///
/// A chain that reaches the same session twice is a record the runtime could not have
/// written; a chain that runs out of parents before reaching the target is a
/// route nobody is authorized for.
async fn discover_authorized_ids(
    sessions: &dyn SchedulerPersistence,
    owner_id: &SessionId,
    target_id: &SessionId,
) -> Result<Vec<SessionId>, Error> {
    let mut ids: Vec<SessionId> = Vec::new();
    let mut current = owner_id.clone();
    for _ in 0..MAX_ANCESTRY_DEPTH {
        if ids.contains(&current) {
            return Err(Error::InvalidRecord);
        }
        ids.push(current.clone());
        if current == *target_id {
            return Ok(ids);
        }
        let record = sessions.read_control(&current).await?;
        let Some(parent_id) = record.and_then(|record| record.parent_id) else {
            return Err(Error::InvalidRequest);
        };
        current = parent_id;
    }
    Err(Error::InvalidRecord)
}

/// Writes down what somebody asked to be told about one unit of work, for a
/// caller that already holds this child's lock.
///
/// The reporting contract is saved before the control record admits the work,
/// which makes a control commit that never lands harmless: an explicit retry
/// replaces the stale capture under the same work id.
///
/// # Errors
///
/// [`Error`] naming what the record or the reduction refused.
pub async fn capture_work_policy_locked(
    store: &mut dyn crate::scheduler_persistence::LedgerRecords,
    child_id: &SessionId,
    work_id: &OperationId,
    policy: NotificationPolicy,
    started_at_ms: UnixMillis,
) -> Result<Option<UnixMillis>, Error> {
    let mut ledger = load_or_init(store, child_id).await?;
    ledger.upsert_work_notification(work_id.clone(), policy, started_at_ms)?;
    let next_check_ms = ledger
        .find_work_notification(work_id)
        .ok_or(Error::InvalidRecord)?
        .next_check()?;
    store.save(&ledger).await?;
    Ok(next_check_ms)
}

/// Rebuilds the terminal deliveries that the control record's committed
/// transitions say should exist, answering how many were missing.
///
/// What a terminal delivery is called is derived from the child, the work and
/// the ending, and when it happened is read from the transition event rather
/// than from a clock. Both together are what make this safe to repeat after an
/// interrupted or indeterminate write.
///
/// # Errors
///
/// [`Error::InvalidRecord`] when the control record says a unit of work ended
/// but holds no event saying when, and otherwise whatever the record or the
/// reduction refused.
pub async fn reconcile_terminals_locked(
    store: &mut dyn crate::scheduler_persistence::LedgerRecords,
    record: &Record,
    tracer: &Tracer,
) -> Result<usize, Error> {
    let mut ledger = load_or_init(store, &record.child_id).await?;
    let mut repaired = 0;
    let mut changed = false;
    for work_item in &record.queue {
        let terminal_state = match work_item.status {
            QueueStatus::Completed => TerminalState::Completed,
            QueueStatus::Failed => TerminalState::Failed,
            QueueStatus::Cancelled => TerminalState::Cancelled,
            QueueStatus::Pending | QueueStatus::Running | QueueStatus::AwaitingApproval | QueueStatus::Interrupted => {
                continue;
            }
        };
        let Some(notification) = ledger.find_work_notification(&work_item.id) else {
            continue;
        };
        changed = notification.apply_terminal_stop(terminal_state.state()) || changed;
        if !notification.policy.reports_ending(terminal_state.state()) {
            continue;
        }
        let Some(timestamp_ms) = terminal_transition_timestamp(&record.events, &work_item.id, work_item.status) else {
            return Err(Error::InvalidRecord);
        };
        let id = stable_delivery_id(
            record.child_id.as_str(),
            work_item.id.as_str(),
            terminal_state.state().label(),
        );
        let appended = ledger.append_delivery(DeliveryInput {
            id,
            source_id: record.child_id.clone(),
            target_id: work_item.source_id.clone(),
            work_id: Some(work_item.id.clone()),
            operation_id: None,
            operation_identity_admitted: false,
            timestamp_ms,
            payload: DeliveryPayload::Terminal(terminal_state),
        })?;
        if matches!(appended, AppendResult::Appended(_)) {
            changed = true;
            repaired += 1;
        }
    }
    if changed && let Err(error) = store.save(&ledger).await {
        let error = Error::from(error);
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "terminal reconciliation failed child_id={} repaired={} outcome={}",
            record.child_id.as_str(),
            repaired,
            error.name()
        );
        return Err(error);
    }
    if repaired != 0 {
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "terminal reconciliation committed child_id={} repaired={} outcome=ok",
            record.child_id.as_str(),
            repaired
        );
    }
    Ok(repaired)
}

/// Resolves the approvals whose work has since ended, answering how many.
///
/// Safe to repeat after an interrupted or indeterminate cleanup: an approval
/// already resolved is left alone.
///
/// # Errors
///
/// [`Error`] naming what the record or the reduction refused.
pub async fn reconcile_approvals_locked(
    store: &mut dyn crate::scheduler_persistence::LedgerRecords,
    record: &Record,
    timestamp_ms: UnixMillis,
) -> Result<usize, Error> {
    let Some(mut ledger) = store.load_optional().await? else {
        return Ok(0);
    };
    let changed = ledger.reconcile_pending_work_approvals(&record.child_id, &record.queue, timestamp_ms)?;
    if changed != 0 {
        store.save(&ledger).await?;
    }
    Ok(changed)
}

/// When the control record says one unit of work last moved into that status.
///
/// Read from the newest event backwards, because a unit of work that was
/// resumed and ended again ended at the later of the two.
fn terminal_transition_timestamp(events: &[Event], work_id: &OperationId, status: QueueStatus) -> Option<UnixMillis> {
    events.iter().rev().find_map(|event| match &event.kind {
        EventKind::WorkTransition {
            work_item_id, current, ..
        } if *current == status && work_item_id == work_id => Some(event.timestamp_ms),
        _ => None,
    })
}

/// Resolves every approval this child is still waiting on, answering how many.
///
/// # Errors
///
/// [`Error`] naming what the record or the reduction refused.
pub async fn invalidate_approvals_locked(
    store: &mut dyn crate::scheduler_persistence::LedgerRecords,
    child_id: &SessionId,
    invalidation: Invalidation,
    timestamp_ms: UnixMillis,
) -> Result<usize, Error> {
    let Some(mut ledger) = store.load_optional().await? else {
        return Ok(0);
    };
    let changed = ledger.invalidate_pending_approvals(child_id, invalidation, timestamp_ms)?;
    if changed != 0 {
        store.save(&ledger).await?;
    }
    Ok(changed)
}

/// The queued turn under that work id, if the record holds one.
fn find_queued_work<'queue>(queue: &'queue [QueuedMessage], work_id: &OperationId) -> Option<&'queue QueuedMessage> {
    queue.iter().find(|message| message.id == *work_id)
}

/// What a report about a queued turn in that status would say the child is
/// doing, or nothing when the turn has not started.
const fn notification_state(status: QueueStatus) -> Option<State> {
    match status {
        QueueStatus::Pending => None,
        QueueStatus::Running => Some(State::Running),
        QueueStatus::AwaitingApproval => Some(State::AwaitingApproval),
        QueueStatus::Completed => Some(State::Completed),
        QueueStatus::Failed => Some(State::Failed),
        QueueStatus::Cancelled => Some(State::Cancelled),
        QueueStatus::Interrupted => Some(State::Interrupted),
    }
}

/// The record as it stands, or the empty one this session starts with.
async fn load_or_init(
    store: &mut dyn crate::scheduler_persistence::LedgerRecords,
    session_id: &SessionId,
) -> Result<Ledger, Error> {
    Ok(store
        .load_optional()
        .await?
        .unwrap_or_else(|| Ledger::new(session_id.clone())))
}

#[cfg(test)]
mod tests;
