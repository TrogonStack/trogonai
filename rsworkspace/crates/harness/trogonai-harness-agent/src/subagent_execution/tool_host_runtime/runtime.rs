//! The long-lived host that one subagent tool talks to.

use std::cell::{Cell, RefCell};
use std::task::Waker;

use futures_util::lock::Mutex;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::trace_log;
use trogonai_harness_session::WorkspaceRoot;
use trogonai_harness_session::child_store::ChildStoreError;
use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::layout::generate_session_id;
use trogonai_harness_session::log::Options as SessionLogOptions;
use trogonai_harness_session::start::{StartError, start_child_session};
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::subagent_control::SubagentControlError;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::writable::SessionStartError;
use trogonai_harness_subagent::PageLimit;
use trogonai_harness_subagent::approval_persistence::DurableError;
use trogonai_harness_subagent::approval_persistence::DurableRegistry;
use trogonai_harness_subagent::approval_registry::Registry;
use trogonai_harness_subagent::approval_registry::{RegistryError, RelationshipCompletion, ResolveResult};
use trogonai_harness_subagent::authority::{HostResolver, Resolver};
use trogonai_harness_subagent::authority::{ResolveError, admit_child_permission};
use trogonai_harness_subagent::command::{Command, CreateCommand, RelationshipAction};
use trogonai_harness_subagent::communication::ApprovalStatus;
use trogonai_harness_subagent::communication_store;
use trogonai_harness_subagent::create_store::IdentityStatus;
use trogonai_harness_subagent::create_store::persistence::{NativeReservationPersistence, ReservationPersistence};
use trogonai_harness_subagent::create_store::{
    self, IdentityFinalization, LoadError, LockError, RecordError, SaveError,
};
use trogonai_harness_subagent::fingerprint::{OperationRequestFingerprintInput, RequestFingerprint};
use trogonai_harness_subagent::managed_owner::Owner as ManagedOwner;
use trogonai_harness_subagent::manager::Manager;
use trogonai_harness_subagent::manager::failure::{Failure, FailureCode};
use trogonai_harness_subagent::manager::tree::TreeQuery;
use trogonai_harness_subagent::manager::{Context, Execution};
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_subagent::operation::OperationIdentitySource;
use trogonai_harness_subagent::parent_delivery_projector::Projector;
use trogonai_harness_subagent::tool_host::managed::YieldedWorkRegistry;
use trogonai_harness_subagent::tool_host::operation_identity_resolution;
use trogonai_harness_subagent::tool_host::options::ApprovalResolveOptions;
use trogonai_harness_subagent::tool_host::options::Defaults;
use trogonai_harness_subagent::tool_host::recovery::RecoveryState;
use trogonai_harness_subagent::tool_host::relationship_continuation_load_retryable;
use trogonai_harness_subagent::tool_host::{
    IdentityIssueError, issue_locked_manager_operation_identity, outstanding_identity_completion_was_committed,
};
use trogonai_harness_subagent::tool_host::{
    fresh_child_state, map_create_capability_error, map_create_load_error, map_create_lock_error,
    map_create_save_error, reservation_was_committed,
};
use trogonai_harness_types::SessionId;
use trogonai_harness_workspace::worktree::IsolationUnavailableError;

/// Typed startup outcome for a reserved child identity.
pub enum ChildStartupOutcome<'a> {
    /// Another writer already created this identity; retry Manager admission.
    AlreadyExists,
    /// A fresh writer held until Manager admission completes.
    Created(Box<dyn ChildStartupResource + 'a>),
}

/// An owned fresh writer with explicit admission completion.
#[async_trait::async_trait(?Send)]
pub trait ChildStartupResource {
    /// Discard only if the fresh session remains pristine.
    async fn discard_determinate(self: Box<Self>, host: &SessionHost<'_>);
    /// Preserve a successful or indeterminate admission and release its writer.
    fn park(self: Box<Self>);
}

/// Host-authorized startup without exposing directories or workspace paths.
#[async_trait::async_trait(?Send)]
pub trait ChildStartup {
    /// Start the reserved identity using validated create inputs.
    ///
    /// `workspace_root` is the worktree an isolated child was given. A backend
    /// that cannot start a child anywhere but its parent's root must refuse
    /// one, never start it in the parent's checkout instead.
    async fn start(
        &self,
        child_id: SessionId,
        create: &CreateCommand,
        defaults: &Defaults,
        timestamp: trogonai_harness_types::time::UnixMillis,
        host: &SessionHost<'_>,
        workspace_root: Option<WorkspaceRoot>,
    ) -> Result<ChildStartupOutcome<'_>, StartError>;
}

/// Native adapter retaining the authoritative store and startup policy.
pub struct NativeChildStartup<'a> {
    sessions: &'a SessionStore,
    start: &'a ChildSessionStart,
}

impl<'a> NativeChildStartup<'a> {
    /// Bind startup to the native store and its existing log policy.
    #[must_use]
    pub const fn new(sessions: &'a SessionStore, start: &'a ChildSessionStart) -> Self {
        Self { sessions, start }
    }
}

struct NativeChildResource<'a> {
    sessions: &'a SessionStore,
    writable: trogonai_harness_session::loaded_writable::LoadedWritableSession,
}

#[async_trait::async_trait(?Send)]
impl ChildStartupResource for NativeChildResource<'_> {
    async fn discard_determinate(self: Box<Self>, host: &SessionHost<'_>) {
        self.sessions
            .discard_pristine_native_session(
                trogonai_harness_session::native_writable::NativeWritableSession::from_conversation(self.writable),
                host.tracer,
            )
            .await;
    }

    fn park(mut self: Box<Self>) {
        self.writable.log_mut().park();
    }
}

#[async_trait::async_trait(?Send)]
impl ChildStartup for NativeChildStartup<'_> {
    async fn start(
        &self,
        child_id: SessionId,
        create: &CreateCommand,
        defaults: &Defaults,
        timestamp: trogonai_harness_types::time::UnixMillis,
        host: &SessionHost<'_>,
        workspace_root: Option<WorkspaceRoot>,
    ) -> Result<ChildStartupOutcome<'_>, StartError> {
        let state = fresh_child_state(
            child_id,
            workspace_root.unwrap_or_else(|| self.sessions.workspace_root().clone()),
            create,
            defaults,
            timestamp,
        );
        match start_child_session(self.sessions, state, &self.start.options, host).await {
            Ok(writable) => Ok(ChildStartupOutcome::Created(Box::new(NativeChildResource {
                sessions: self.sessions,
                writable,
            }))),
            Err(StartError::Start(SessionStartError::AlreadyExists)) => Ok(ChildStartupOutcome::AlreadyExists),
            Err(error) => Err(error),
        }
    }
}

/// Persistence services issued together for one authoritative backend.
///
/// Every member must address the same session namespace and canonical locks.
/// Ordinary execution retains its writer through an issued session resource.
pub struct RuntimeBackend<'a> {
    /// Ordinary-owner execution, cancellation, and recovery issuance.
    pub ordinary: std::rc::Rc<dyn crate::subagent_execution::owner::persistence::OrdinaryExecutionPersistence + 'a>,
    /// Manager and relationship issuance.
    pub manager: &'a dyn trogonai_harness_subagent::manager_persistence::ManagerPersistence,
    /// Approval, notification and delivery issuance.
    pub scheduler: &'a dyn trogonai_harness_subagent::scheduler_persistence::SchedulerPersistence,
    /// Authority reads from the same backend.
    pub authority: Box<dyn trogonai_harness_subagent::authority::persistence::AuthorityPersistence + 'a>,
    /// Identity reservation issuance.
    pub reservations: Box<dyn ReservationPersistence + 'a>,
    /// Fresh child startup.
    pub startup: Box<dyn ChildStartup + 'a>,
    /// Managed execution and registry issuance.
    pub managed: Box<dyn super::managed::ManagedExecutionPersistence + 'a>,
    /// The checkout this backend's sessions work in, which an isolated
    /// child's worktree is made from; `None` for a backend that has none of
    /// its own, which then refuses isolation.
    pub workspace_root: Option<std::path::PathBuf>,
}

impl<'a> RuntimeBackend<'a> {
    /// Issue the native family from one store and startup policy.
    #[must_use]
    pub fn native(sessions: &'a SessionStore, start: &'a ChildSessionStart) -> Self {
        Self {
            ordinary: std::rc::Rc::new(
                crate::subagent_execution::owner::persistence::NativeOrdinaryExecutionPersistence::new(sessions),
            ),
            manager: sessions,
            scheduler: sessions,
            authority: Box::new(
                trogonai_harness_subagent::authority::persistence::NativeAuthorityPersistence::new(sessions),
            ),
            reservations: Box::new(NativeReservationPersistence::new(sessions)),
            startup: Box::new(NativeChildStartup::new(sessions, start)),
            managed: Box::new(super::managed::NativeManagedExecutionPersistence::new(sessions, start)),
            workspace_root: Some(sessions.workspace_root().as_path().to_path_buf()),
        }
    }
}

pub(super) type RuntimeResolver<'a> =
    Resolver<'a, Box<dyn trogonai_harness_subagent::authority::persistence::AuthorityPersistence + 'a>>;

/// Everything one subagent tool needs to answer one root session's commands.
///
/// [`Registry`] owns its persistence here and hands it back through [`Registry::persistence`],
/// so the two fields collapse into one and the self-reference goes away.
///
/// [`SessionId`] has already proved that, so this cannot fail.
pub struct Runtime<'call> {
    pub(super) ordinary:
        std::rc::Rc<dyn crate::subagent_execution::owner::persistence::OrdinaryExecutionPersistence + 'call>,
    reservations: Box<dyn ReservationPersistence + 'call>,
    pub(super) managed_persistence: Box<dyn super::managed::ManagedExecutionPersistence + 'call>,
    startup: Box<dyn ChildStartup + 'call>,
    pub(super) host: &'call SessionHost<'call>,
    pub(super) root_id: SessionId,
    pub(super) manager: Manager<'call>,
    pub(super) approvals: Registry<DurableRegistry<'call>>,
    pub(super) managed: ManagedOwner<DurableRegistry<'call>>,
    pub(super) admission_mutex: Mutex<()>,
    pub(super) yielded: RefCell<YieldedWorkRegistry>,
    pub(super) authority_resolver: RuntimeResolver<'call>,
    pub(super) scheduler: &'call dyn trogonai_harness_subagent::scheduler_persistence::SchedulerPersistence,
    relationships: &'call dyn trogonai_harness_subagent::manager_persistence::ManagerPersistence,
    pub(super) recovery_state: Cell<RecoveryState>,
    pub(super) recovery_waiters: RefCell<Vec<Waker>>,
    /// The children of this root running a turn right now, under the root's cap.
    pub(super) running: super::running::RunningChildren,
    /// What isolating a child in a git worktree of its own takes, when the
    /// host offers it.
    pub(super) worktrees: super::worktrees::ChildWorktrees<'call>,
    /// Why a create's worktree could not be made, by the operation it was
    /// for, until whoever answers that operation takes it.
    ///
    /// A [`Failure`] carries only a code, so without this a model would read
    /// `isolation_unavailable` and nothing about why, such as a git too old
    /// for what the worktree needs.
    isolation_refusals: RefCell<Vec<(OperationId, IsolationUnavailableError)>>,
}

impl<'call> Runtime<'call> {
    /// A runtime answering for `root_id`.
    ///
    /// The runner a child's turn goes through is not stored here: each call that
    /// can drive a child passes its own, borrowing that call's context.
    #[must_use]
    pub fn new(
        sessions: &'call SessionStore,
        host: &'call SessionHost<'call>,
        root_id: SessionId,
        host_authority: &'call dyn HostResolver,
        child_session_start: &'call ChildSessionStart,
    ) -> Self {
        Self::with_backend(
            RuntimeBackend::native(sessions, child_session_start),
            host,
            root_id,
            host_authority,
        )
    }

    /// Construct all typed runtime services from one backend family.
    #[must_use]
    pub fn with_backend(
        backend: RuntimeBackend<'call>,
        host: &'call SessionHost<'call>,
        root_id: SessionId,
        host_authority: &'call dyn HostResolver,
    ) -> Self {
        Self {
            ordinary: backend.ordinary,
            managed_persistence: backend.managed,
            reservations: backend.reservations,
            startup: backend.startup,
            host,
            root_id,
            manager: Manager::with_backend(backend.manager, Default::default()),
            approvals: Registry::new(DurableRegistry::with_persistence(backend.scheduler, host)),
            managed: ManagedOwner::new(Registry::new(DurableRegistry::with_persistence(
                backend.scheduler,
                host,
            )))
            .with_tracer(std::sync::Arc::clone(host.tracer))
            .with_parent_cancel(host.cancel.clone()),
            authority_resolver: Resolver::with_persistence(backend.authority, host_authority),
            scheduler: backend.scheduler,
            relationships: backend.manager,
            admission_mutex: Mutex::new(()),
            yielded: RefCell::default(),
            recovery_state: Cell::new(RecoveryState::Pending),
            recovery_waiters: RefCell::default(),
            running: super::running::RunningChildren::new(trogonai_harness_config::MaxRunningSubagents::default()),
            worktrees: super::worktrees::ChildWorktrees::unavailable(backend.workspace_root),
            isolation_refusals: RefCell::default(),
        }
    }

    /// Caps how many of this root's children may run a turn at the same time.
    ///
    /// A request that would start one more is refused as `too_many_running_children` rather
    /// than queued, so the model decides what to wait for instead of stalling behind it.
    #[must_use]
    pub fn with_running_child_limit(mut self, limit: trogonai_harness_config::MaxRunningSubagents) -> Self {
        self.running = super::running::RunningChildren::new(limit);
        self
    }

    /// Lets this runtime give a child that asks for it a git worktree of its
    /// own, made through `process` under `home`.
    ///
    /// Without both, a request for isolation is refused with the reason, and
    /// shared children are unaffected either way.
    #[must_use]
    pub fn with_worktrees(
        mut self,
        process: Option<&'call dyn trogonai_harness_host::ProcessSpawn>,
        home: Option<trogonai_harness_workspace::worktree::AgentHome>,
    ) -> Self {
        self.worktrees = self.worktrees.with(process, home);
        self
    }

    /// How many of this root's children are running a turn right now.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn running_child_count(&self) -> usize {
        self.running.count()
    }

    /// Inject managed persistence from the same backend family as the other services.
    pub fn with_managed_persistence(
        mut self,
        persistence: Box<dyn super::managed::ManagedExecutionPersistence + 'call>,
    ) -> Self {
        self.managed_persistence = persistence;
        self
    }

    /// Use reservation issuance supplied by the canonical persistence backend.
    #[must_use]
    pub fn with_reservations(mut self, reservations: Box<dyn ReservationPersistence + 'call>) -> Self {
        self.reservations = reservations;
        self
    }

    /// Supply typed child startup from the persistence backend.
    #[must_use]
    pub fn with_child_startup(mut self, startup: Box<dyn ChildStartup + 'call>) -> Self {
        self.startup = startup;
        self
    }

    /// Which root session this runtime answers for.
    #[must_use]
    pub const fn root_id(&self) -> &SessionId {
        &self.root_id
    }

    /// How far the one-time reconciliation after a restart has got.
    #[must_use]
    pub fn recovery_state(&self) -> RecoveryState {
        self.recovery_state.get()
    }

    /// What a write through this runtime is stamped, timed and cancelled
    /// against.
    #[must_use]
    pub const fn session_host(&self) -> &'call SessionHost<'call> {
        self.host
    }

    /// What a parent turn is shown of its children, over this runtime's own
    /// sessions.
    ///
    /// Handing out the projector rather than the store is deliberate. A caller
    /// holding the store could pair it with a different runtime's host, and a
    /// child whose deliveries were prepared from one store and acknowledged
    /// against another would fail silently. Taking both halves from one
    /// runtime is what makes that unrepresentable.
    #[must_use]
    pub const fn parent_projector(&self) -> Projector<'call> {
        Projector::with_persistence(self.relationships, self.scheduler)
    }

    /// Whether `candidate` hangs anywhere off `root_id`'s tree.
    pub async fn is_attached(&self, root_id: &SessionId, candidate: &SessionId) -> bool {
        let query = TreeQuery {
            root_id: root_id.clone(),
            cursor: None,
            anchor_id: Some(candidate.clone()),
            limit: PageLimit::ONE,
        };
        match self.manager.snapshot(self.host, &query).await {
            Err(_) => false,
            Ok(snapshot) => matches!(
                snapshot.nodes.as_slice(),
                [node] if &node.child_id == candidate
            ),
        }
    }

    /// Whether `candidate_parent_id` is the session directly above `child_id`.
    pub async fn is_direct_parent(&self, child_id: &SessionId, candidate_parent_id: &SessionId) -> bool {
        self.manager.is_direct_parent(child_id, candidate_parent_id).await
    }
}

/// Why the root's create-operation record could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum IdentityRecordError {
    /// The hold on the root's managed children refused.
    #[error(transparent)]
    Capability(#[from] SubagentControlError),
    /// The writer's lock on the record was not taken.
    #[error(transparent)]
    Lock(#[from] LockError),
    /// The record would not read back.
    #[error(transparent)]
    Load(#[from] LoadError),
    /// The record would not be filed.
    #[error(transparent)]
    Save(#[from] SaveError),
    /// The record refused the change.
    #[error(transparent)]
    Record(#[from] RecordError),
}

/// Why the root could not be given the issuance its next operation runs under.
#[derive(Debug, thiserror::Error)]
pub enum IssueIdentityError {
    /// The hold on the root's managed children refused.
    #[error(transparent)]
    Capability(#[from] SubagentControlError),
    /// The record would not give one out.
    #[error(transparent)]
    Issue(#[from] IdentityIssueError),
}

impl Runtime<'_> {
    /// Takes the issuance this root's next manager operation runs under.
    ///
    /// # Errors
    ///
    /// [`IssueIdentityError`] when the hold refuses or the record will not
    /// give one out.
    pub async fn issue_operation_identity(
        &self,
        invocation_id: &str,
        source: OperationIdentitySource,
    ) -> Result<u64, IssueIdentityError> {
        let mut store = self
            .reservations
            .open(&self.root_id)
            .await?
            .lock(self.host)
            .await
            .map_err(IdentityIssueError::from)?;
        Ok(issue_locked_manager_operation_identity(store.as_mut(), &self.root_id, invocation_id, source).await?)
    }

    /// Whether the record still holds `operation_id` in flight.
    ///
    /// # Errors
    ///
    /// [`IdentityRecordError`] when the hold, the lock or the read refuses.
    pub async fn operation_identity_outstanding(
        &self,
        operation_id: &OperationId,
    ) -> Result<bool, IdentityRecordError> {
        let mut store = self.reservations.open(&self.root_id).await?.lock(self.host).await?;
        let Some(record) = store.load_optional().await? else {
            return Ok(false);
        };
        Ok(record.has_outstanding(operation_id))
    }

    /// Retires `operation_id` from the record, when the finalization asks it.
    ///
    /// A write whose landing is unknown is read back before it is reported,
    /// because an operation that did retire and is reported as failed leaves
    /// the caller believing it is still in flight.
    ///
    /// # Errors
    ///
    /// [`IdentityRecordError`] when the hold, the lock, the read or the write
    /// refuses.
    pub async fn finalize_operation_identity(
        &self,
        operation_id: &OperationId,
        finalization: IdentityFinalization,
    ) -> Result<(), IdentityRecordError> {
        let mut store = self.reservations.open(&self.root_id).await?.lock(self.host).await?;
        let Some(mut record) = store.load_optional().await? else {
            return Ok(());
        };
        if !record.finalize_identity(operation_id, finalization)? {
            return Ok(());
        }
        if let Err(error) = store.save(&record).await {
            let indeterminate = matches!(error, SaveError::Child(ChildStoreError::CommitIndeterminate));
            if !indeterminate || !outstanding_identity_completion_was_committed(store.as_mut(), operation_id).await? {
                return Err(IdentityRecordError::Save(error));
            }
        }
        Ok(())
    }

    /// Retires `operation_id`, which succeeded.
    ///
    /// # Errors
    ///
    /// [`IdentityRecordError`], as [`Runtime::finalize_operation_identity`].
    pub async fn complete_operation_identity(&self, operation_id: &OperationId) -> Result<(), IdentityRecordError> {
        self.finalize_operation_identity(operation_id, IdentityFinalization::Retire)
            .await
    }
}

use crate::subagent_execution::tool_host_runtime::constants::{TRACE_ID_BYTES, TRACE_SCOPE};

/// As much of `value` as a trace line carries, cut on a character boundary.
pub(super) fn trace_id(value: &str) -> &str {
    trogonai_harness_text::boundary::prefix_by_bytes(value, TRACE_ID_BYTES)
}

/// Why an approval could not be read back off the child that asked.
#[derive(Debug, thiserror::Error)]
pub enum ApprovalLookupError {
    /// The hold on the child's managed children refused.
    #[error(transparent)]
    Capability(#[from] SubagentControlError),
    /// The child's communication record would not read back.
    #[error(transparent)]
    Load(#[from] communication_store::LoadError),
}

impl Runtime<'_> {
    /// Whether the child has already settled this relationship approval.
    ///
    /// # Errors
    ///
    /// [`ApprovalLookupError`] when the hold or the read refuses.
    pub async fn relationship_approval_is_terminal(
        &self,
        child_id: &SessionId,
        request_id: &OperationId,
    ) -> Result<bool, ApprovalLookupError> {
        let mut transaction = self.relationships.read(child_id).await?;
        let Some(mut ledger) = transaction.ledger().load_optional().await? else {
            return Ok(false);
        };
        let Some(approval) = ledger.find_approval(request_id) else {
            return Ok(false);
        };
        let Some(relationship) = approval.subject.relationship() else {
            return Ok(false);
        };
        if relationship.operation_id() != request_id {
            return Ok(false);
        }
        Ok(matches!(
            approval.resolution.status(),
            ApprovalStatus::Denied | ApprovalStatus::Cancelled | ApprovalStatus::Stale | ApprovalStatus::Consumed
        ))
    }

    /// Retires the issuance a resolved relationship approval ran under.
    ///
    /// A cleanup that fails is written down and dropped: the answer itself
    /// landed, and failing the caller here would report an answer that stood
    /// as one that did not.
    pub async fn retire_resolved_relationship_identity(&self, request_id: &OperationId, child_id: &SessionId) {
        if let Err(error) = self.complete_operation_identity(request_id).await {
            trace_log!(
                self.host.tracer,
                TRACE_SCOPE,
                "relationship approval identity cleanup failed request_id={} child_id={} outcome={}",
                trace_id(request_id.as_str()),
                trace_id(child_id.as_str()),
                error
            );
        }
    }

    /// Hands a relationship approval back for another attempt.
    pub async fn release_relationship_continuation(
        &self,
        options: &ApprovalResolveOptions,
        result_error: RegistryError,
        reason: &str,
    ) -> RegistryError {
        if let Err(error) = self
            .approvals
            .complete_relationship(
                self.host.tracer,
                &options.request_id,
                &options.child_id,
                RelationshipCompletion::RetryableFailure,
                options.timestamp_ms,
            )
            .await
        {
            return error;
        }
        trace_log!(
            self.host.tracer,
            TRACE_SCOPE,
            "relationship approval deferred request_id={} child_id={} outcome={}",
            trace_id(options.request_id.as_str()),
            trace_id(options.child_id.as_str()),
            reason
        );
        result_error
    }

    /// Settles a relationship approval that will never apply.
    pub async fn terminalize_relationship_continuation(
        &self,
        options: &ApprovalResolveOptions,
        reason: &str,
    ) -> RegistryError {
        if let Err(error) = self
            .approvals
            .complete_relationship(
                self.host.tracer,
                &options.request_id,
                &options.child_id,
                RelationshipCompletion::TerminalFailure,
                options.timestamp_ms,
            )
            .await
        {
            return error;
        }
        self.retire_resolved_relationship_identity(&options.request_id, &options.child_id)
            .await;
        trace_log!(
            self.host.tracer,
            TRACE_SCOPE,
            "relationship approval invalidated request_id={} child_id={} outcome={}",
            trace_id(options.request_id.as_str()),
            trace_id(options.child_id.as_str()),
            reason
        );
        RegistryError::StaleRequest
    }

    /// What a failed read of the approval's durable record means for it.
    ///
    /// Allocation failure is not a modelled outcome in this workspace, so both arrive as
    /// [`RegistryError::CommitFailed`].
    pub async fn relationship_continuation_load_failed(
        &self,
        options: &ApprovalResolveOptions,
        error: DurableError,
    ) -> RegistryError {
        if relationship_continuation_load_retryable(error) {
            self.release_relationship_continuation(options, RegistryError::CommitFailed, error.name())
                .await
        } else {
            self.terminalize_relationship_continuation(options, error.name()).await
        }
    }

    /// Settles a relationship approval whose change has been applied.
    ///
    /// # Errors
    ///
    /// [`RegistryError`] when the registry will not record the completion.
    pub async fn finish_applied_relationship(
        &self,
        options: &ApprovalResolveOptions,
        action: RelationshipAction,
    ) -> Result<ResolveResult, RegistryError> {
        self.approvals
            .complete_relationship(
                self.host.tracer,
                &options.request_id,
                &options.child_id,
                RelationshipCompletion::Succeeded,
                options.timestamp_ms,
            )
            .await?;
        self.retire_resolved_relationship_identity(&options.request_id, &options.child_id)
            .await;
        trace_log!(
            self.host.tracer,
            TRACE_SCOPE,
            "relationship approval applied request_id={} child_id={} action={}",
            trace_id(options.request_id.as_str()),
            trace_id(options.child_id.as_str()),
            action.label()
        );
        Ok(ResolveResult::Accepted)
    }
}
impl Runtime<'_> {
    /// Settles what permission mode a model-issued command may ask for.
    ///
    /// Returns whether the command is admitted at all. A create that named no
    /// mode is filled in with the one its parent may pass down, which is why
    /// the command is taken by mutable reference.
    ///
    /// # Errors
    ///
    /// [`ResolveError`] when the caller's own authority cannot be read.
    pub async fn admit_model_command(
        &self,
        command: &mut Command,
        caller_id: &SessionId,
        root_permission_mode: PermissionMode,
    ) -> Result<bool, ResolveError> {
        let requested = match &*command {
            Command::Create(create) => create
                .permission_mode_explicit
                .then_some(create.configuration.permission_mode),
            Command::Configure(configure) => match configure.permission_mode {
                Some(mode) => Some(mode),
                None => return Ok(true),
            },
            Command::Inspect(_) | Command::Message(_) | Command::Relationship(_) | Command::Lifecycle(_) => {
                return Ok(true);
            }
        };
        let parent_permission_mode = if caller_id == &self.root_id {
            root_permission_mode
        } else {
            self.authority_resolver.resolve(caller_id).await?.view().permission_mode
        };
        let Ok(admitted) = admit_child_permission(parent_permission_mode, requested) else {
            return Ok(false);
        };
        if let Command::Create(create) = command
            && !create.permission_mode_explicit
        {
            create.configuration.permission_mode = admitted;
        }
        Ok(true)
    }

    /// Lets go of the identity a settled command was reserved under.
    ///
    /// The outcome is taken and returned here instead, so a caller cannot keep reading the one
    /// that was replaced.
    pub async fn finish_operation_result(
        &self,
        operation_id: &OperationId,
        result: Result<Execution, Failure>,
    ) -> Result<Execution, Failure> {
        if operation_identity_resolution(&result).finalization() == IdentityFinalization::Retain {
            return result;
        }
        match self
            .finalize_operation_identity(operation_id, IdentityFinalization::Retire)
            .await
        {
            Ok(()) => result,
            Err(_) => Err(Failure::execute(FailureCode::ControlCommitIndeterminate)),
        }
    }
}

/// What starting one child session takes, beyond the child itself.
///
/// They are handed to a [`Runtime`] at construction instead, so a child's log is written the
/// way whoever built the runtime asked for.
pub struct ChildSessionStart {
    /// How the child's log is written.
    pub options: SessionLogOptions,
    /// What a wait for the child's first commit boundary is spent on.
    pub wait: HeldCommitWait,
}

/// What a record that will hold no more creates means for one.
fn map_create_record_error(error: RecordError) -> Failure {
    Failure::execute(match error {
        RecordError::TooManyOutstanding => FailureCode::ControlRecordTooLarge,
        RecordError::Exhausted => FailureCode::GenerationExhausted,
    })
}

/// What a create operation's reservation settled on.
enum Reservation {
    /// The record already held this operation, and named the child it made.
    Replayed {
        /// The child the earlier attempt reserved.
        child_id: SessionId,
        /// Whether the match was against the fingerprint the runtime used to compute.
        legacy_implicit_auto: bool,
    },
    /// The record had never seen it, and now holds the child it will make.
    Fresh(SessionId),
}

impl Runtime<'_> {
    /// The refusal of a create whose worktree could not be made, keeping why
    /// for [`Self::take_isolation_refusal`] under the create's operation.
    fn isolation_unavailable(&self, context: &Context, why: IsolationUnavailableError) -> Failure {
        trace_log!(
            self.host.tracer,
            TRACE_SCOPE,
            "child isolation unavailable code={}",
            why.code()
        );
        if let Some(operation_id) = &context.operation_id {
            self.isolation_refusals.borrow_mut().push((operation_id.clone(), why));
        }
        Failure::execute(FailureCode::IsolationUnavailable)
    }

    /// Why `operation_id`'s create could not be isolated, if it could not;
    /// each reason is handed out once.
    pub(super) fn take_isolation_refusal(&self, operation_id: &OperationId) -> Option<IsolationUnavailableError> {
        let mut refusals = self.isolation_refusals.borrow_mut();
        let index = refusals.iter().position(|(id, _)| id == operation_id)?;
        Some(refusals.swap_remove(index).1)
    }

    /// Starts a child, reserving its name before anything else can.
    ///
    /// The reservation is written down before the child is started, so that an
    /// attempt repeated under the same operation name finds the child the first
    /// one meant to make rather than making a second.
    ///
    /// The arm is the parameter here, so a command that is not a create cannot be passed at
    /// all.
    ///
    /// It is a [`FailureCode::StoreFailure`] here, because every other way this call can refuse
    /// is already a [`Failure`] and a caller should not have two channels to read.
    ///
    /// # Errors
    ///
    /// [`Failure`] naming what the record, the lock, or the manager refused.
    pub async fn create_child(
        &self,
        create: CreateCommand,
        context: &mut Context,
        defaults: &Defaults,
    ) -> Result<Execution, Failure> {
        let mut create = create;
        // Read before the reservation is saved: a child that asked for a
        // worktree it cannot have is refused, never started in the parent's
        // checkout, and leaves nothing behind. A model's create was already
        // read, and refused there with the reason, so its plan is reused.
        let plan = match context.worktree_plan.take() {
            Some(plan) => Some(plan),
            None => self
                .worktrees
                .plan_for(create.configuration.isolation)
                .await
                .map_err(|why| self.isolation_unavailable(context, why))?,
        };
        let command = Command::Create(create.clone());
        let mut store = self
            .reservations
            .open(&self.root_id)
            .await
            .map_err(map_create_capability_error)?
            .lock(self.host)
            .await
            .map_err(map_create_lock_error)?;
        let mut record = store
            .load_optional()
            .await
            .map_err(map_create_load_error)?
            .unwrap_or_else(|| create_store::Record::new(self.root_id.clone()));
        let Some(operation_id) = context.operation_id.clone() else {
            return Err(Failure::execute(FailureCode::OperationIdRequired));
        };

        let identity = OperationRequestFingerprintInput {
            command: &command,
            actor_id: context.actor_id.as_str(),
            target_id: "",
            source_id: None,
            effective_parent_id: Some(context.actor_id.as_str()),
        };
        let request_fingerprint = RequestFingerprint::of(&identity);
        let legacy_request_fingerprint = RequestFingerprint::legacy_implicit_auto_create(&identity);

        let reservation = if let Some(entry) = record.find(&operation_id) {
            let primary_matches = entry.request_fingerprint == request_fingerprint;
            let legacy_matches = legacy_request_fingerprint.is_some_and(|legacy| entry.request_fingerprint == legacy);
            if !primary_matches && !legacy_matches {
                return Err(Failure::execute(FailureCode::OperationConflict));
            }
            Reservation::Replayed {
                child_id: entry.child_id.clone(),
                legacy_implicit_auto: !primary_matches && legacy_matches,
            }
        } else if record.classify(&operation_id) == IdentityStatus::Expired {
            return Err(Failure::execute(FailureCode::OperationReplayExpired));
        } else {
            let mut reserved_id = generate_session_id(self.host.clock.as_ref(), self.host.entropy);
            let mut entry = create_store::Entry {
                operation_id: operation_id.clone(),
                request_fingerprint,
                child_id: reserved_id.clone(),
            };
            reserved_id = store
                .prepare_create(&entry, context.timestamp_ms)
                .await
                .map_err(map_create_save_error)?;
            entry.child_id = reserved_id.clone();
            record.append(entry).map_err(map_create_record_error)?;
            if let Err(error) = store.save(&record).await {
                let indeterminate = matches!(error, SaveError::Child(ChildStoreError::CommitIndeterminate));
                if !indeterminate
                    || !reservation_was_committed(store.as_mut(), &operation_id, &request_fingerprint, &reserved_id)
                        .await
                        .map_err(map_create_load_error)?
                {
                    return Err(map_create_save_error(error));
                }
            }
            Reservation::Fresh(reserved_id)
        };

        // The reservation is durable the moment it is chosen or saved above;
        // nothing past this point touches the record again. Dropping the
        // lock here, before the nested dispatch below, keeps it from being
        // held across a call that may need to take this same lock on this
        // same session again: `mutate_create` takes the identically named
        // control lock on the child it was just told about, and when that
        // child's minted id happens to be this call's own root, the two
        // locks name the same physical file. Held across the dispatch, the
        // second acquisition could only ever contend with the first.
        drop(store);

        let child_id = match reservation {
            Reservation::Replayed {
                child_id,
                legacy_implicit_auto,
            } => {
                if legacy_implicit_auto {
                    create.configuration.permission_mode = PermissionMode::Auto;
                }
                child_id
            }
            Reservation::Fresh(child_id) => child_id,
        };
        let effective_command = Command::Create(create.clone());
        context.created_child_id = Some(child_id.clone());

        let result = self.manager.execute(self.host, &effective_command, context).await;
        match &result {
            Err(failure) if failure.code == FailureCode::SessionNotFound => {}
            _ => return result,
        }

        // Only now, with the child known not to exist yet, so a replay of a
        // create whose worktree was since cleaned up does not make it again.
        let workspace_root = match &plan {
            None => None,
            Some(plan) => {
                let (worktree, root) = self
                    .worktrees
                    .provision(plan, &child_id)
                    .await
                    .map_err(|why| self.isolation_unavailable(context, why))?;
                context.created_child_worktree = Some(worktree);
                Some(root)
            }
        };

        let writable = match self
            .startup
            .start(
                child_id,
                &create,
                defaults,
                context.timestamp_ms,
                self.host,
                workspace_root,
            )
            .await
        {
            Ok(ChildStartupOutcome::Created(writable)) => writable,
            Ok(ChildStartupOutcome::AlreadyExists) => {
                return self.manager.execute(self.host, &effective_command, context).await;
            }
            Err(_) => return Err(Failure::execute(FailureCode::StoreFailure)),
        };
        let result = self.manager.execute(self.host, &effective_command, context).await;
        complete_child_startup(writable, &result, self.host).await;
        result
    }
}

async fn complete_child_startup(
    writable: Box<dyn ChildStartupResource + '_>,
    result: &Result<Execution, Failure>,
    host: &SessionHost<'_>,
) {
    if matches!(result, Err(failure) if failure.code != FailureCode::ControlCommitIndeterminate) {
        writable.discard_determinate(host).await;
    } else {
        writable.park();
    }
}

#[cfg(test)]
mod tests;
