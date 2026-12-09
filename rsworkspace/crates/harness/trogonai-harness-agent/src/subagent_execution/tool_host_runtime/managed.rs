//! Managed subagent admission, startup, and feedback delivery.
//!
//! This is the concrete half of the policy in
//! `trogonai_harness_subagent::tool_host::managed`. The admission mutex deliberately spans
//! the durable registry update and slot creation: a running registry entry
//! must never become visible before the corresponding live slot exists.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_permissions::root_context::RootUserContext;
use trogonai_harness_session::log::Options as SessionLogOptions;
use trogonai_harness_session::start::{StartError, start_writable_session};
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::store_types::{ResumeOptions, ResumeTarget};
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_subagent::child_limit::ChildLimit;
use trogonai_harness_subagent::child_state::{DelegatedQueuedMessage, Store};
use trogonai_harness_subagent::child_visibility::mark_child_session;
use trogonai_harness_subagent::child_worktree::{ChildWorktree, append_worktree};
use trogonai_harness_subagent::configuration::Configuration;
use trogonai_harness_subagent::control_store;
use trogonai_harness_subagent::execution::capture::CaptureRequest;
use trogonai_harness_subagent::execution::preferences::TurnPreferences;
use trogonai_harness_subagent::execution::recovery::RunOutcome;
use trogonai_harness_subagent::execution::services::ServiceError;
use trogonai_harness_subagent::lifecycle::{Mode, State};
use trogonai_harness_subagent::live_metrics::Snapshot;
use trogonai_harness_subagent::managed_owner::{
    ActiveSteering, FeedbackResult, ManagedCaptureRequest, ManagedTurnContext, ManagedTurnServices, WaitError,
    run_one as run_managed_one,
};
use trogonai_harness_subagent::model_contract::{ModelRequest, feedback_result, request_fingerprint};
use trogonai_harness_subagent::name::{OperationId, SubagentName};
use trogonai_harness_subagent::operation::OperationIdentitySource;
use trogonai_harness_subagent::text::RootUserEvidence;
use trogonai_harness_subagent::tool_host::managed::{
    ManagedAdmission, ManagedExecutionResult, ManagedObservationError, RunningCapacity, TERMINAL_WAIT_PULSE_MS,
    YieldedResult, admit_managed_work, append_feedback_yielded_results, assistant_text_for_work,
    collect_yielded_results, complete_managed_result, default_yielded_capacity, effective_defaults,
    encode_managed_execution, encode_steering_pending, fresh_managed_child_state, limit_rejected, make_managed_work,
    managed_caller_is_root, managed_caller_unavailable_result, managed_error_result, managed_isolation_refusal,
    managed_observation_failure, managed_work_still_running, steering_delivery_from_sequence, take_captured_result,
};
use trogonai_harness_subagent::tool_host::options::ExecuteOptions;
use trogonai_harness_subagent::tool_host::status_publisher::{StatusPublisher, attach_status_presentation};
use trogonai_harness_subagent::work_events::{TransitionInput, append_revision};
use trogonai_harness_subagent::{AdmissionSnapshot, QueueStatus, QueuedMessage};
use trogonai_harness_types::operation::BoundOperationId;
use trogonai_harness_types::recovery::ModelFailureDiagnostic;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{SessionId, WorkId};
use trogonai_harness_workspace::worktree::{IsolationUnavailableError, WorktreePlan};

use crate::subagent_adapter::CHILD_TURN_ID;
use crate::subagent_adapter::steering::ChildSteering;
use crate::subagent_execution::owner::ResumeAccess;
use crate::subagent_execution::tool_host_runtime::running::RunningChildPermit;
use crate::subagent_execution::tool_host_runtime::{ChildRunner, DelegationNote, DelegationStep};
use crate::subagent_execution::turn_context::{SessionWrite, TurnContext};
use crate::worker_runtime::WorkerRuntime;

use super::runtime::Runtime;

use crate::subagent_execution::tool_host_runtime::constants::MAX_HISTORY_TURNS;
use trogonai_harness_tooling::subagent_label::SteeringDelivery;

/// Guards a turn's worker-processing flag, clearing it on every exit path.
///
/// A local copy of `owner::run::ProcessingGuard`, which is private to that
/// module: the managed driver needs the same defer-style cleanup but cannot
/// reach that one.
struct ProcessingGuard {
    worker: Rc<RefCell<WorkerRuntime>>,
    tracer: Arc<Tracer>,
}

impl Drop for ProcessingGuard {
    fn drop(&mut self) {
        self.worker.borrow_mut().finish_processing(&self.tracer);
    }
}

struct ManagedApprovalWorker {
    waiter: crate::subagent_execution::turn_context::permission::TurnWaiter,
    worker: Rc<RefCell<WorkerRuntime>>,
    tracer: Arc<Tracer>,
    cancel: trogonai_harness_host::CancelToken,
}

impl std::fmt::Debug for ManagedApprovalWorker {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("ManagedApprovalWorker").finish_non_exhaustive()
    }
}

#[async_trait::async_trait(?Send)]
impl trogonai_harness_subagent::approval_registry::ApprovalWaiter for ManagedApprovalWorker {
    async fn submit_response_after_commit(
        &self,
        request_id: u64,
        response: trogonai_harness_permissions::PromptResponse,
        commit: trogonai_harness_subagent::approval_registry::ApprovalCommit<'_>,
    ) -> Result<
        trogonai_harness_subagent::approval_registry::ResponseSubmission,
        trogonai_harness_subagent::approval_registry::PersistenceError,
    > {
        trogonai_harness_subagent::approval_registry::ApprovalWaiter::submit_response_after_commit(
            &self.waiter,
            request_id,
            response,
            commit,
        )
        .await
    }

    fn cancel_approval_turn(&self) {
        self.cancel.cancel();
        // An observer may hold the worker while registering a refused approval.
        if let Ok(mut worker) = self.worker.try_borrow_mut() {
            worker.cancel_approval_turn(&self.tracer);
        }
    }
}

/// Hands a running turn's steering route to the managed owner.
type AttachSteering<'a> = dyn Fn(&SessionId, &str, Rc<dyn ActiveSteering>) -> bool + 'a;
type AttachWorker<'a> =
    dyn Fn(&SessionId, &str, Rc<dyn trogonai_harness_subagent::approval_registry::ApprovalWaiter>) -> bool + 'a;

/// [`ManagedTurnServices`], reached through the [`Runtime`] fields the seam
/// needs, plus the per-call resume access and failure diagnostic that do not
/// belong on the runtime.
/// Execution services retained by the existing managed driver.
pub struct ManagedServices<'a> {
    persistence: &'a dyn ManagedExecutionPersistence,
    host: &'a SessionHost<'a>,
    child_runner: &'a dyn ChildRunner,
    authority_resolver: &'a super::runtime::RuntimeResolver<'a>,
    access: &'a ResumeAccess<'a>,
    /// Hands the running turn's steering route to the managed owner.
    attach_steering: &'a AttachSteering<'a>,
    attach_worker: &'a AttachWorker<'a>,
    /// The failed turn's own diagnostic, captured by [`Self::run`] while
    /// `TurnContext` is still alive, for [`ManagedTurnServices::run_failure_diagnostic`]
    /// to hand back afterward. Mirrors the non-managed sibling driver's own
    /// read of `turn.failure_diagnostic()` (`owner/run.rs:456`) -- without
    /// this, a failed managed turn's reason collapses to `run_one`'s generic
    /// `"agent_execution: {error}"` fallback, which prints nothing but
    /// `ServiceError`'s fixed `Display` text (e.g. "the provider failed that
    /// turn"), discarding whatever specific cause the turn itself recorded.
    last_failure_diagnostic: RefCell<Option<ModelFailureDiagnostic>>,
}

impl fmt::Debug for ManagedServices<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManagedServices").finish_non_exhaustive()
    }
}

/// The child's committed assistant text for one unit of work, if any.
async fn managed_result_text(
    persistence: &dyn ManagedExecutionPersistence,
    host: &SessionHost<'_>,
    child_id: &SessionId,
    work_id: &str,
) -> Option<String> {
    persistence.result_text(host, child_id, work_id).await
}

/// Converts one managed queue entry into the turn loop's own queued-message
/// shape.
///
/// Every one-off managed child (the only kind this driver runs today) carries it as `""`
/// regardless.
fn to_queued_message(message: DelegatedQueuedMessage) -> Result<QueuedMessage, ServiceError> {
    let id = OperationId::new(message.id).map_err(|_| ServiceError::ProviderFailed)?;
    let source_id = SessionId::new(message.source_id).map_err(|_| ServiceError::ProviderFailed)?;
    let mut queued = QueuedMessage::new(id, source_id, message.content, UnixMillis::new(message.created_at_ms));
    queued.root_user_intent_context = if message.root_user_intent_context.is_empty() {
        None
    } else {
        RootUserContext::parse(&message.root_user_intent_context).ok()
    };
    queued.root_user_evidence =
        RootUserEvidence::claimed(&message.root_user_messages, message.root_user_evidence_complete);
    Ok(queued)
}

#[async_trait::async_trait(?Send)]
impl ManagedTurnServices for ManagedServices<'_> {
    async fn capture(&self, request: ManagedCaptureRequest) -> Result<AdmissionSnapshot, ServiceError> {
        let capture_request = CaptureRequest {
            child_id: request.child_id,
            parent_id: request.parent_id,
            source_id: request.source_id,
            // The managed path has no persistent agent identity or config
            // for `admission_input` to read: it never inspects
            // `configuration` at all (confirmed by inspection), so this
            // placeholder carries no behavioral weight.
            configuration: Configuration::new(managed_placeholder_name()),
            preferences: request.preferences,
        };
        Runtime::capture_admission_with(self.authority_resolver, &capture_request).await
    }

    /// Runs one managed child's turn.
    ///
    /// The approval registry stays closed until a real answer-delivery path
    /// exists for managed children. The concrete turn waiter below supports
    /// cancellation and forwarding; installing it does not grant a child an
    /// unresolved approval wait that the native UI cannot answer.
    async fn run(
        &self,
        ctx: &mut ManagedTurnContext,
        message: DelegatedQueuedMessage,
        admission: AdmissionSnapshot,
    ) -> Result<RunOutcome, ServiceError> {
        self.persistence.run(self, ctx, message, admission).await
    }

    /// The diagnostic [`Self::run`] captured off the failed `TurnContext`
    /// itself, when it recorded one. Falls back to `run_one`'s own generic
    /// `"agent_execution: {error}"` (via the trait default this overrides)
    /// only when the turn never set a reason -- the same fallback order the
    /// non-managed sibling driver uses (`owner/run.rs:455-459`:
    /// `turn.failure_diagnostic().or_else(|| run_error...)`).
    fn run_failure_diagnostic(&self, error: ServiceError) -> Option<ModelFailureDiagnostic> {
        let _ = error;
        self.last_failure_diagnostic.borrow_mut().take()
    }
}

/// Validated inputs for managed child startup and first control admission.
pub struct ManagedChildStart<'a> {
    /// Parent authority.
    pub root_id: &'a SessionId,
    /// Reserved child identity.
    pub child_id: &'a SessionId,
    /// Bound operation identity.
    pub work_id: &'a str,
    /// Effective model preferences.
    pub defaults: &'a trogonai_harness_subagent::tool_host::options::Defaults,
    /// Admission timestamp.
    pub timestamp_ms: UnixMillis,
    /// Validated managed request.
    pub request: &'a ModelRequest,
    /// Inherited permission mode.
    pub permission_mode: PermissionMode,
    /// The worktree an isolated child was given, which its session starts in.
    pub worktree: Option<&'a ChildWorktree>,
}

/// Portable startup inputs; live services never cross the transport.
///
/// Neither does a worktree. Isolation is offered only by a runtime that runs
/// git itself, so a request that crossed a transport always starts its child
/// in the parent's root, and a startup with a worktree is refused rather than
/// sent.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct ManagedChildRequest {
    /// Parent that owns the durable reservation.
    pub parent: SessionId,
    /// Reserved child.
    pub child: SessionId,
    /// Reserved operation.
    pub work: String,
    /// Effective preferences.
    pub defaults: trogonai_harness_subagent::tool_host::options::Defaults,
    /// Validated request.
    pub request: ModelRequest,
    /// Inherited mode.
    pub permission_mode: PermissionMode,
    /// Admission time.
    pub timestamp: UnixMillis,
}
impl ManagedChildRequest {
    /// Borrow the input consumed by canonical native startup.
    pub fn input(&self) -> ManagedChildStart<'_> {
        ManagedChildStart {
            root_id: &self.parent,
            child_id: &self.child,
            work_id: &self.work,
            defaults: &self.defaults,
            timestamp_ms: self.timestamp,
            request: &self.request,
            permission_mode: self.permission_mode,
            worktree: None,
        }
    }
}

/// Storage issuance for managed execution over one authoritative backend.
#[async_trait::async_trait(?Send)]
pub trait ManagedExecutionPersistence {
    /// Open the parent's canonical managed registry.
    async fn open_records(
        &self,
        parent: &SessionId,
    ) -> Result<Box<dyn trogonai_harness_subagent::scheduler_persistence::ManagedRecords>, ManagedRuntimeError>;
    /// Ensure session, control record and child visibility without replacing existing state.
    async fn ensure_child(
        &self,
        host: &SessionHost<'_>,
        input: ManagedChildStart<'_>,
    ) -> Result<(), ManagedRuntimeError>;
    /// Resume and execute through the existing child runner.
    async fn run(
        &self,
        services: &ManagedServices<'_>,
        ctx: &mut ManagedTurnContext,
        message: DelegatedQueuedMessage,
        admission: AdmissionSnapshot,
    ) -> Result<RunOutcome, ServiceError>;
    /// Read committed assistant text, preserving unavailable-result behavior.
    async fn result_text(&self, host: &SessionHost<'_>, child_id: &SessionId, work_id: &str) -> Option<String>;
}

/// Native managed storage using the same session backend as ordinary children.
pub struct NativeManagedExecutionPersistence<'a> {
    sessions: &'a SessionStore,
    start: &'a super::runtime::ChildSessionStart,
}
impl<'a> NativeManagedExecutionPersistence<'a> {
    /// Bind the canonical backend and native startup policy.
    pub const fn new(sessions: &'a SessionStore, start: &'a super::runtime::ChildSessionStart) -> Self {
        Self { sessions, start }
    }
    /// Writes the child's control record the first time it is admitted, the
    /// way `mutate_create` (`trogonai_harness_subagent::manager::mutation`) writes one for
    /// a non-managed create.
    ///
    /// Without it, `Resolver::walk_ancestry` (`trogonai_harness_subagent::authority`) finds
    /// no record at depth 0 for a managed child, and every one of that
    /// child's own tool calls fails admission with
    /// `ResolveError::ChildNotAttached` before a turn ever runs -- the
    /// managed driver creates the session and the managed-owner registry
    /// entry, and marks the child's owner-visibility marker through
    /// [`mark_child_session`], but never files the control record itself.
    ///
    /// Left alone on every later admission of the same child: only a first,
    /// absent record is written, mirroring `reduce_create`'s own
    /// `current.is_some()` guard against clobbering a persistent child's
    /// accumulated generation, grants and history with a fresh one --
    /// `ensure_managed_child_session` runs on every `Ready` admission, not
    /// only a child's first, since a persistent child already known to the
    /// managed-owner registry is re-admitted here on each later turn too.
    async fn ensure_control_record(
        &self,
        host: &SessionHost<'_>,
        input: &ManagedChildStart<'_>,
    ) -> Result<(), ManagedRuntimeError> {
        let ManagedChildStart {
            root_id,
            child_id,
            work_id,
            timestamp_ms,
            request,
            permission_mode,
            worktree,
            ..
        } = *input;
        let mut capability = self
            .sessions
            .open_subagent_control_writable(child_id)
            .await
            .map_err(|_| ManagedRuntimeError::StateUnavailable)?;
        let mut store = control_store::Store::new(&mut capability, child_id.clone());
        let _lock = store
            .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
            .await
            .map_err(|_| ManagedRuntimeError::StateUnavailable)?;
        if store
            .load_optional()
            .await
            .map_err(|_| ManagedRuntimeError::StateUnavailable)?
            .is_some()
        {
            return Ok(());
        }
        let operation_id = OperationId::new(work_id.to_owned()).map_err(|_| ManagedRuntimeError::StateUnavailable)?;
        let queue = vec![QueuedMessage::new(
            operation_id.clone(),
            root_id.clone(),
            managed_child_content(request),
            timestamp_ms,
        )];
        let mut record = control_store::Record {
            child_id: child_id.clone(),
            generation: 0,
            parent_id: Some(root_id.clone()),
            mode: managed_child_mode(request),
            // Written into the record rather than carried with the turn,
            // because every later resolution of this child's authority reads
            // it from here: a restart, a resume or a reopen narrows the same.
            configuration: Configuration {
                permission_mode,
                access: request.access(),
                ..Configuration::new(managed_child_name(request))
            },
            // A record's own internal-consistency rules
            // (`Record::semantics_hold`) tie `state` to `queue`: `Idle`
            // requires `Mode::Persistent` and an empty queue, and
            // `Mode::OneOff` requires exactly one queued entry regardless of
            // state. A `ModelRequest` always carries something to say (`task`
            // or `message`), so `Queued` with that one entry, still `Pending`,
            // holds for both modes -- mirroring `build_create_record`'s own
            // `if command.prompt.is_some() { State::Queued }` branch, which
            // is the only branch a managed child's request ever takes.
            state: State::Queued,
            archived_from: None,
            queue,
            events: Vec::new(),
            operations: Vec::new(),
            next_event_sequence: 1,
            notification_cursor: 0,
            events_evicted_through: 0,
            queue_evicted: false,
            legacy_replay_closed: false,
            model_replay_floor: 0,
            human_replay_floor: 0,
            model_epoch_high: 0,
            human_epoch_high: 0,
            created_at_ms: timestamp_ms,
            updated_at_ms: timestamp_ms,
            // Kept with the child, so its resume, cleanup and report after a
            // restart still know where it works.
            worktree: worktree.cloned(),
        };
        // A queued entry needs a matching `WorkTransition` event before
        // `semantics_hold` accepts it -- the same `None -> Pending` transition
        // `finish_mutation` (`trogonai_harness_subagent::manager::mutation`) appends for
        // `OutcomeCode::Created`, built here through the same public helper
        // that appends it there.
        append_revision(
            &mut record,
            &[TransitionInput {
                work_item_id: operation_id,
                previous: None,
                current: QueueStatus::Pending,
                reason: None,
            }],
            timestamp_ms,
        )
        .map_err(|_| ManagedRuntimeError::StateUnavailable)?;
        store
            .save(&record)
            .await
            .map_err(|_| ManagedRuntimeError::StateUnavailable)
    }
}
struct NativeManagedRecords {
    capability: trogonai_harness_session::child_store::SessionChildCapability,
    parent: SessionId,
}
#[async_trait::async_trait(?Send)]
impl trogonai_harness_subagent::scheduler_persistence::ManagedRecords for NativeManagedRecords {
    fn parent_id(&self) -> &SessionId {
        &self.parent
    }
    async fn acquire_lock(
        &mut self,
        clock: &dyn trogonai_harness_host::Clock,
        timer: &dyn trogonai_harness_host::Timer,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<
        Box<dyn trogonai_harness_subagent::scheduler_persistence::ManagedLock>,
        trogonai_harness_subagent::child_state::StoreLockError,
    > {
        Ok(Box::new(
            Store::new(&mut self.capability, self.parent.clone())
                .acquire_lock(clock, timer, cancel)
                .await?,
        ))
    }
    async fn load(
        &mut self,
    ) -> Result<trogonai_harness_subagent::child_state::Registry, trogonai_harness_subagent::child_state::StoreLoadError>
    {
        Store::new(&mut self.capability, self.parent.clone()).load().await
    }
    async fn save(
        &mut self,
        registry: &trogonai_harness_subagent::child_state::Registry,
    ) -> Result<(), trogonai_harness_subagent::child_state::StoreSaveError> {
        Store::new(&mut self.capability, self.parent.clone())
            .save(registry)
            .await
    }
}
#[async_trait::async_trait(?Send)]
impl ManagedExecutionPersistence for NativeManagedExecutionPersistence<'_> {
    async fn open_records(
        &self,
        parent: &SessionId,
    ) -> Result<Box<dyn trogonai_harness_subagent::scheduler_persistence::ManagedRecords>, ManagedRuntimeError> {
        Ok(Box::new(NativeManagedRecords {
            capability: self
                .sessions
                .open_subagent_control_writable(parent)
                .await
                .map_err(|_| ManagedRuntimeError::StateUnavailable)?,
            parent: parent.clone(),
        }))
    }
    async fn ensure_child(
        &self,
        host: &SessionHost<'_>,
        input: ManagedChildStart<'_>,
    ) -> Result<(), ManagedRuntimeError> {
        let ManagedChildStart {
            root_id,
            child_id,
            work_id,
            defaults,
            timestamp_ms,
            request: _,
            permission_mode: _,
            worktree,
        } = input;
        let workspace_root = match worktree {
            None => self.sessions.workspace_root().clone(),
            Some(worktree) => worktree.workspace_root().ok_or(ManagedRuntimeError::StateUnavailable)?,
        };
        let state = fresh_managed_child_state(
            child_id.clone(),
            workspace_root,
            WorkId::new(work_id.to_owned()).map_err(|_| ManagedRuntimeError::StateUnavailable)?,
            defaults,
            timestamp_ms,
        );
        match start_writable_session(self.sessions, state, &self.start.options, self.start.wait.clone(), host).await {
            Ok(mut writable) => writable.log_mut().park(),
            Err(StartError::Start(trogonai_harness_session::writable::SessionStartError::AlreadyExists)) => {}
            Err(_) => return Err(ManagedRuntimeError::StateUnavailable),
        }
        self.ensure_control_record(host, &input).await?;
        mark_child_session(self.sessions, root_id, child_id)
            .await
            .map_err(|_| ManagedRuntimeError::StateUnavailable)
    }

    async fn run(
        &self,
        services: &ManagedServices<'_>,
        ctx: &mut ManagedTurnContext,
        message: DelegatedQueuedMessage,
        admission: AdmissionSnapshot,
    ) -> Result<RunOutcome, ServiceError> {
        let (resume, worktree) = crate::subagent_execution::owner::persistence::isolated_resume(
            self.sessions,
            &ctx.child_id,
            services.access.resume,
        )
        .await;
        let loaded = self
            .sessions
            .resume_target_for_write(
                &ResumeTarget::Id(ctx.child_id.clone()),
                &resume,
                services.access.images,
                services.access.wait,
                services.host,
            )
            .await
            .map_err(|_| ServiceError::ProviderFailed)?;
        let mut message = message;
        super::worktrees::brief_first_turn(worktree.as_ref(), loaded.state().history.turns(), &mut message.content);

        let mut resource = NativeManagedSessionResource { loaded };
        let capability = self
            .sessions
            .open_subagent_control_writable(&ctx.child_id)
            .await
            .map_err(|_| ServiceError::ProviderFailed)?;
        run_with_resource(
            &mut resource,
            Box::new(
                trogonai_harness_subagent::scheduler_persistence::NativeLedgerScope::new(
                    capability,
                    ctx.child_id.clone(),
                ),
            ),
            services,
            ctx,
            message,
            admission,
        )
        .await
    }

    async fn result_text(&self, host: &SessionHost<'_>, child_id: &SessionId, work_id: &str) -> Option<String> {
        let state = self
            .sessions
            .load_read_only(child_id, &ResumeOptions::default(), host)
            .await
            .ok()?;
        assistant_text_for_work(state.history.turns(), work_id).map(str::to_owned)
    }
}

struct NativeManagedSessionResource {
    loaded: trogonai_harness_session::loaded_writable::LoadedWritableSession,
}
impl crate::subagent_execution::owner::persistence::OrdinarySessionResource for NativeManagedSessionResource {
    fn state(&self) -> &trogonai_harness_session::durable_state::DurableSessionState {
        self.loaded.state()
    }
    fn turn<'a>(
        &'a mut self,
        max: usize,
        session: SessionWrite<'a>,
        tracer: Arc<Tracer>,
    ) -> Result<TurnContext<'a>, trogonai_harness_session::runtime::InvalidContextHistoryStart> {
        TurnContext::new(&mut self.loaded, max, session, tracer)
    }
}
/// Execute the existing managed child runner with backend-issued writer and ledger ownership.
pub async fn run_with_resource(
    loaded: &mut dyn crate::subagent_execution::owner::persistence::OrdinarySessionResource,
    ledger: Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerScope>,
    services: &ManagedServices<'_>,
    ctx: &mut ManagedTurnContext,
    message: DelegatedQueuedMessage,
    admission: AdmissionSnapshot,
) -> Result<RunOutcome, ServiceError> {
    let mut communication_slot = Some(ledger);
    let log_options = SessionLogOptions::default();
    let session_write = SessionWrite {
        options: &log_options,
        host: services.host,
    };
    let tracer: Arc<Tracer> = Arc::clone(services.host.tracer);
    let work_id = trogonai_harness_types::WorkId::new(ctx.work_id.clone()).map_err(|_| ServiceError::ProviderFailed)?;

    let mut turn = loaded
        .turn(MAX_HISTORY_TURNS, session_write, Arc::clone(&tracer))
        .map_err(|_| ServiceError::ProviderFailed)?;
    turn = turn
        .for_child(ctx.child_id.clone())
        .running_work(work_id)
        .with_live_authority(services.authority_resolver);

    let worker = Rc::clone(turn.worker_runtime());
    worker.borrow_mut().begin_direct_processing(CHILD_TURN_ID);
    let _processing_guard = ProcessingGuard {
        worker: Rc::clone(&worker),
        tracer: Arc::clone(&tracer),
    };

    if !(services.attach_worker)(
        &ctx.child_id,
        &ctx.work_id,
        Rc::new(ManagedApprovalWorker {
            waiter: crate::subagent_execution::turn_context::permission::TurnWaiter::new(
                Rc::clone(&worker),
                Arc::clone(&tracer),
            ),
            worker: Rc::clone(&worker),
            tracer: Arc::clone(&tracer),
            cancel: ctx.cancel.clone(),
        }),
    ) {
        return Err(ServiceError::Cancelled);
    }
    (services.attach_steering)(
        &ctx.child_id,
        &ctx.work_id,
        Rc::new(ChildSteering::new(
            Rc::clone(&worker),
            Arc::clone(&tracer),
            admission.model.clone(),
            admission.permission_mode,
        )),
    );

    let queued = to_queued_message(message)?;

    let result = services
        .child_runner
        .run(&mut turn, queued, admission, &ctx.cancel, &mut communication_slot)
        .await;
    // `RunOutcome::Completed` carries no guarantee the turn committed
    // anything -- its own doc says as much: "a turn that ran but
    // committed nothing is graded as a failure by the caller rather than
    // reported as one here." The non-managed sibling driver does this
    // grading itself (`owner/run.rs:441-446`:
    // `if turn.committed() { WorkOutcome::Completed } else { WorkOutcome::Failed }`).
    // Without the same grading here, a child whose HTTP call failed
    // inside the turn loop (caught there rather than propagated as an
    // `Err`) reports back as `Completed` with nothing committed, landing
    // on `run_one`'s `Ok(RunOutcome::Completed)` arm and surfacing as the
    // unrelated-looking `child_result_unavailable` refusal instead of a
    // failure carrying the turn's own diagnostic.
    let result = match result {
        Ok(RunOutcome::Completed) if !turn.committed() => Err(ServiceError::ProviderFailed),
        other => other,
    };
    if result.is_err()
        && let Some(reason) = turn.failure_diagnostic()
    {
        *services.last_failure_diagnostic.borrow_mut() = Some(ModelFailureDiagnostic::new(reason.as_str()));
    }
    result
}

/// Why managed orchestration could not read or update its durable state.
#[derive(Debug, thiserror::Error)]
pub enum ManagedRuntimeError {
    /// The caller cancelled the parent operation.
    #[error("managed execution cancelled")]
    Cancelled,
    /// A stop arrived after completion had entered durable publication.
    #[error("managed stop arrived after completion admission")]
    StopTooLate,
    /// The managed-child registry or session could not be read or written.
    #[error("managed state unavailable")]
    StateUnavailable,
    /// The runtime cannot retain another yielded continuation.
    #[error("too many yielded continuations")]
    YieldCapacity,
    /// The run asked for a git worktree of its own and none could be made.
    #[error(transparent)]
    Isolation(#[from] IsolationUnavailableError),
}

impl Runtime<'_> {
    /// Admits one managed request and starts its live slot as one serialized
    /// operation.
    ///
    /// A request that starts a turn comes back with the place it holds among the root's
    /// running children, which the caller keeps for as long as it drives that turn. A
    /// request refused at the root's running cap, or for want of room to retain its
    /// continuation, comes back as [`ManagedAdmission::Rejected`] with nothing saved.
    pub async fn admit_and_start_managed_work(
        &self,
        request: &ModelRequest,
        operation_id: &str,
        options: &ExecuteOptions<'_>,
        steering_parent: bool,
        resolved_model: Option<&trogonai_harness_types::ModelId>,
        worktree_plan: Option<&WorktreePlan>,
    ) -> Result<(ManagedAdmission, Option<RunningChildPermit<'_>>), ManagedRuntimeError> {
        let _admission = self.admission_mutex.lock().await;
        if self.host.cancel.is_cancelled() {
            return Err(ManagedRuntimeError::Cancelled);
        }

        let mut store = self
            .managed_persistence
            .open_records(&self.root_id)
            .await
            .map_err(|_| ManagedRuntimeError::StateUnavailable)?;
        let _lock = store
            .acquire_lock(self.host.clock.as_ref(), self.host.timer, self.host.cancel)
            .await
            .map_err(|_| ManagedRuntimeError::StateUnavailable)?;
        let mut registry = store.load().await.map_err(|_| ManagedRuntimeError::StateUnavailable)?;
        let defaults = effective_defaults(
            &options.defaults,
            &trogonai_harness_subagent::tool_host::managed::DefaultsOverride {
                model: request.override_().model.as_ref(),
                effort: request.override_().effort,
            },
            resolved_model,
        );
        let active = make_managed_work(operation_id, request, options);
        let new_child_id =
            trogonai_harness_session::layout::generate_session_id(self.host.clock.as_ref(), self.host.entropy);
        let new_child_id = store
            .prepare_work(operation_id, &new_child_id, options.timestamp_ms)
            .await
            .map_err(|_| ManagedRuntimeError::StateUnavailable)?;
        // Taken before admission, under the admission mutex, so two calls cannot both see
        // the last free place. Admission decides whether this request needs it at all.
        let permit = self.running.try_admit();
        let running = if permit.is_some() {
            RunningCapacity::Available
        } else {
            RunningCapacity::Exhausted
        };
        let admission = admit_managed_work(
            &mut registry,
            request,
            operation_id,
            active,
            new_child_id,
            running,
            |_| true,
            |child| {
                trogonai_harness_subagent::tool_host::managed::capture_prior_yielded(
                    &mut self.yielded.borrow_mut(),
                    child,
                    None,
                )
            },
        )
        .map_err(|_| ManagedRuntimeError::StateUnavailable)?;
        let yielded_capacity = default_yielded_capacity(steering_parent);
        if matches!(admission, ManagedAdmission::Ready { .. })
            && !self.yielded.borrow().has_room_for(operation_id, yielded_capacity)
        {
            // Refused before the registry is saved, so the child admission just made in
            // memory is dropped rather than left running with nothing to drive it.
            return Ok((limit_rejected(None, ChildLimit::WaitingChildren), None));
        }
        // Made before the registry is saved, for the same reason: a run that
        // cannot have the worktree it asked for is refused with nothing left
        // behind, never started in the parent's checkout.
        let worktree = match (&admission, worktree_plan) {
            (ManagedAdmission::Ready { child_id }, Some(plan)) => {
                Some(self.worktrees.provision(plan, child_id).await?.0)
            }
            _ => None,
        };
        store
            .save(&registry)
            .await
            .map_err(|_| ManagedRuntimeError::StateUnavailable)?;

        if let ManagedAdmission::Ready { child_id } = &admission {
            self.managed_persistence
                .ensure_child(
                    self.host,
                    ManagedChildStart {
                        root_id: &self.root_id,
                        child_id,
                        work_id: operation_id,
                        defaults: &defaults,
                        timestamp_ms: options.timestamp_ms,
                        request,
                        permission_mode: options.parent_permission_mode,
                        worktree: worktree.as_ref(),
                    },
                )
                .await?;
            self.yielded
                .borrow_mut()
                .retain_yielded(
                    child_id.clone(),
                    WorkId::new(operation_id.to_owned()).map_err(|_| ManagedRuntimeError::StateUnavailable)?,
                    options.max_result_bytes,
                    yielded_capacity,
                )
                .map_err(|_| ManagedRuntimeError::YieldCapacity)?;
            if let Err(error) = self
                .managed
                .start_work(
                    child_id.clone(),
                    WorkId::new(operation_id.to_owned()).map_err(|_| ManagedRuntimeError::StateUnavailable)?,
                )
                .await
            {
                self.yielded.borrow_mut().remove_yielded(child_id, operation_id);
                return Err(match error {
                    trogonai_harness_subagent::managed_owner::StartError::OwnerClosed
                    | trogonai_harness_subagent::managed_owner::StartError::ThreadSpawnFailed => {
                        ManagedRuntimeError::StateUnavailable
                    }
                });
            }
            if let Some(permit) = &permit {
                permit.bind(child_id.clone());
            }
            return Ok((admission, permit));
        }
        Ok((admission, None))
    }

    /// Runs the serialized managed admission and feedback-retry loop.
    ///
    /// A newly started cooperative slot is returned as pending; the caller
    /// drives that slot and later observes or prepares its yielded result.
    pub async fn execute_managed(
        &self,
        runner: &dyn ChildRunner,
        request: &ModelRequest,
        options: &ExecuteOptions<'_>,
        steering_parent: bool,
        access: &ResumeAccess<'_>,
    ) -> Result<ManagedExecutionResult, ManagedRuntimeError> {
        if !managed_caller_is_root(&options.caller_id, &self.root_id) {
            return Ok(managed_caller_unavailable_result());
        }
        // Read before an identity is issued or anything else is saved, so a
        // run that cannot be isolated is refused with nothing to clean up.
        let worktree_plan = match self.worktrees.plan_for(request.isolation()).await {
            Ok(plan) => plan,
            Err(why) => return Ok(managed_isolation_refusal(&why)),
        };
        let epoch = match options.identity_epoch {
            Some(epoch) => epoch.get(),
            None => self
                .issue_operation_identity(options.invocation_id.as_str(), OperationIdentitySource::Model)
                .await
                .map_err(|_| ManagedRuntimeError::StateUnavailable)?,
        };
        let operation_id = BoundOperationId::issued(
            options.invocation_id.as_str(),
            OperationIdentitySource::Model.into(),
            epoch,
        )
        .to_string();
        let fingerprint = request_fingerprint(request);
        let queued = encode_managed_execution(&feedback_result(
            trogonai_harness_tooling::subagent_label::SteeringDelivery::Queued,
        ));

        let override_model = request.override_().model;
        let resolved_model = match trogonai_harness_subagent::tool_host::managed::resolve_override_model(
            options.defaults.provider,
            override_model.as_ref().map(trogonai_harness_types::ModelId::as_str),
            Some(options.model_override_resolver.as_ref()),
        ) {
            trogonai_harness_subagent::tool_host::managed::OverrideModelResolution::Accepted(model) => model,
            trogonai_harness_subagent::tool_host::managed::OverrideModelResolution::Rejected(failure) => {
                return Ok(encode_managed_execution(&failure));
            }
        };

        loop {
            if self.host.cancel.is_cancelled() {
                return Err(ManagedRuntimeError::Cancelled);
            }
            if let Some(replay) = self.managed.feedback_replay(&operation_id, fingerprint) {
                return Ok(match replay {
                    FeedbackResult::Receipt(delivery) => encode_managed_execution(&feedback_result(delivery)),
                    FeedbackResult::Conflict => managed_error_result("operation_conflict"),
                    FeedbackResult::Waiting => managed_error_result("state_unavailable"),
                    FeedbackResult::Unavailable => managed_error_result("state_unavailable"),
                    FeedbackResult::Cancelled => managed_error_result("child_cancelled"),
                    FeedbackResult::Capacity => managed_error_result("feedback_capacity"),
                });
            }

            let (admission, running) = match self
                .admit_and_start_managed_work(
                    request,
                    &operation_id,
                    options,
                    steering_parent,
                    resolved_model.as_ref(),
                    worktree_plan.as_ref(),
                )
                .await
            {
                Ok(admitted) => admitted,
                Err(ManagedRuntimeError::Isolation(why)) => {
                    return Ok(managed_isolation_refusal(&why));
                }
                Err(error) => return Err(error),
            };
            match admission {
                ManagedAdmission::Feedback { child_id, work_id } => {
                    let result = {
                        let _admission = self.admission_mutex.lock().await;
                        if self.host.cancel.is_cancelled() {
                            return Err(ManagedRuntimeError::Cancelled);
                        }
                        let mut store = self
                            .managed_persistence
                            .open_records(&self.root_id)
                            .await
                            .map_err(|_| ManagedRuntimeError::StateUnavailable)?;
                        self.managed
                            .steer(
                                store.as_mut(),
                                &child_id,
                                work_id.as_str(),
                                &operation_id,
                                fingerprint,
                                request.message_text().unwrap_or(""),
                                self.host.clock.as_ref(),
                                self.host.timer,
                                self.host.cancel,
                            )
                            .await
                    };
                    if let FeedbackResult::Receipt(delivery) = &result {
                        runner.note_delegation(DelegationNote {
                            child_id: &child_id,
                            work_id: work_id.as_str(),
                            operation_id: &operation_id,
                            step: match delivery {
                                SteeringDelivery::Queued => DelegationStep::FeedbackQueued,
                                SteeringDelivery::Applied => DelegationStep::FeedbackApplied,
                                SteeringDelivery::NotApplied => DelegationStep::FeedbackNotApplied,
                            },
                        });
                    }
                    match result {
                        FeedbackResult::Receipt(trogonai_harness_tooling::subagent_label::SteeringDelivery::Queued) => {
                            return Ok(queued);
                        }
                        FeedbackResult::Receipt(delivery) => {
                            return Ok(encode_managed_execution(&feedback_result(delivery)));
                        }
                        FeedbackResult::Waiting => {
                            self.host
                                .timer
                                .sleep(Duration::from_millis(
                                    trogonai_harness_subagent::tool_host::managed::TERMINAL_WAIT_PULSE_MS,
                                ))
                                .await;
                        }
                        FeedbackResult::Unavailable => {
                            return Ok(managed_error_result("state_unavailable"));
                        }
                        FeedbackResult::Cancelled => {
                            return Ok(managed_error_result("child_cancelled"));
                        }
                        FeedbackResult::Conflict => {
                            return Ok(managed_error_result("operation_conflict"));
                        }
                        FeedbackResult::Capacity => {
                            return Ok(managed_error_result("feedback_capacity"));
                        }
                    }
                }
                ManagedAdmission::Rejected { code, .. } => {
                    return Ok(managed_error_result(code));
                }
                ManagedAdmission::Ready { child_id } => {
                    if steering_parent {
                        return Ok(encode_steering_pending(&child_id, &operation_id));
                    }
                    let override_ = request.override_();
                    let defaults = effective_defaults(
                        &options.defaults,
                        &trogonai_harness_subagent::tool_host::managed::DefaultsOverride {
                            model: override_.model.as_ref(),
                            effort: override_.effort,
                        },
                        resolved_model.as_ref(),
                    );
                    let preferences = TurnPreferences {
                        service_tier: defaults.service_tier,
                        model: defaults.model.clone(),
                        effort: defaults.effort.clone(),
                    };
                    self.drive_managed_child(runner, &child_id, access, preferences, options.timestamp_ms)
                        .await?;
                    // The turn is over, whatever it came to; its place goes back now rather
                    // than after its result is read.
                    drop(running);
                    let mut result = self
                        .observe_managed_state(&child_id, &operation_id, &defaults, options, || false)
                        .await?;
                    // The run is over, so an isolated child's worktree goes now if
                    // it changed nothing, and the parent is told which it was.
                    if let Some(report) = self.settle_finished_run_worktree(&child_id).await {
                        result.body = append_worktree(&result.body, &report);
                    }
                    return Ok(result);
                }
                ManagedAdmission::Completed { child_id, observation } => {
                    runner.note_delegation(DelegationNote {
                        child_id: &child_id,
                        work_id: &operation_id,
                        operation_id: &operation_id,
                        step: DelegationStep::Replayed,
                    });
                    let assistant_text =
                        managed_result_text(self.managed_persistence.as_ref(), self.host, &child_id, &operation_id)
                            .await;
                    let mut result = complete_managed_result(&observation, assistant_text.as_deref());
                    // A replay answers as the first answer did, worktree
                    // included. Settling again is what rebuilds that report:
                    // a removed worktree is reported from its record, a kept
                    // one is read again, and one a lost first answer never
                    // got to clean up is cleaned up now.
                    if let Some(report) = self.settle_finished_run_worktree(&child_id).await {
                        result.body = append_worktree(&result.body, &report);
                    }
                    return Ok(result);
                }
            }
        }
    }

    /// Runs one managed child's turn to completion and publishes the outcome.
    ///
    /// Calls `run_managed_one` exactly once and goes straight to `complete_slot` - no restart
    /// loop, unlike the six-conjunct inline restart check `owner::run::slot_main` runs for the
    /// non-managed path. A reader who knows the non-managed restart loop should not read this
    /// absence as an omission.
    ///
    /// [`Owner::complete_slot`]: trogonai_harness_subagent::managed_owner::Owner::complete_slot
    async fn drive_managed_child(
        &self,
        runner: &dyn ChildRunner,
        child_id: &SessionId,
        access: &ResumeAccess<'_>,
        preferences: TurnPreferences,
        timestamp_ms: UnixMillis,
    ) -> Result<(), ManagedRuntimeError> {
        let mut store = self
            .managed_persistence
            .open_records(&self.root_id)
            .await
            .map_err(|_| ManagedRuntimeError::StateUnavailable)?;
        let slots = self.managed.slots();
        let services = ManagedServices {
            persistence: self.managed_persistence.as_ref(),
            host: self.host,
            child_runner: runner,
            authority_resolver: &self.authority_resolver,
            access,
            attach_worker: &|child_id, work_id, worker| self.managed.attach_active_worker(child_id, work_id, worker),
            attach_steering: &|child_id, work_id, steering| self.attach_managed_steering(child_id, work_id, steering),
            last_failure_diagnostic: RefCell::new(None),
        };
        let outcome = run_managed_one(
            &self.managed,
            &slots,
            child_id,
            store.as_mut(),
            &services,
            preferences,
            self.host.tracer,
            timestamp_ms,
            self.host.clock.as_ref(),
            self.host.timer,
            self.host.cancel,
        )
        .await;
        // Cancellation ends execution, not publication of the terminal outcome.
        let publication_cancel = trogonai_harness_host::CancelToken::new();
        self.managed
            .complete_slot(
                store.as_mut(),
                child_id,
                outcome,
                self.host.clock.as_ref(),
                self.host.timer,
                &publication_cancel,
            )
            .await;
        Ok(())
    }

    /// Returns retained continuations followed by changed feedback receipts.
    #[must_use]
    pub fn prepare_yielded(&self, feedback_result_bytes: usize) -> Vec<YieldedResult> {
        append_feedback_yielded_results(
            collect_yielded_results(self.yielded.borrow().items()),
            &self.managed.feedback_updates(),
            feedback_result_bytes,
        )
    }

    /// Marks one feedback delivery change as observed by its caller.
    pub fn acknowledge_feedback(&self, child_id: &SessionId, operation_id: &str, sequence: u64) {
        let Some(delivery) = steering_delivery_from_sequence(sequence) else {
            return;
        };
        self.managed.acknowledge_feedback(child_id, operation_id, delivery);
    }

    fn take_captured(&self, child_id: &SessionId, work_id: &str) -> Option<ManagedExecutionResult> {
        take_captured_result(&mut self.yielded.borrow_mut(), child_id, work_id)
    }

    /// Marks one retained continuation as delivered.
    pub fn acknowledge_yielded(&self, child_id: &SessionId, work_id: &str) {
        self.yielded.borrow_mut().acknowledge_yielded(child_id, work_id);
    }

    /// Whether retained managed work still needs delivery.
    #[must_use]
    pub fn has_pending_yielded(&self) -> bool {
        self.yielded.borrow().has_pending_yielded()
    }

    /// The managed request that delivers a model's `message` command to a
    /// child that is running a managed turn, or `None` when the child is not.
    pub async fn managed_steering_request(
        &self,
        command: &trogonai_harness_subagent::command::Command,
    ) -> Option<ModelRequest> {
        let trogonai_harness_subagent::command::Command::Message(
            trogonai_harness_subagent::command::MessageCommand::Send { id, content },
        ) = command
        else {
            return None;
        };
        if !self.managed.has_running_child(id) {
            return None;
        }
        let agent = {
            let _admission = self.admission_mutex.lock().await;
            let mut store = self.managed_persistence.open_records(&self.root_id).await.ok()?;
            let mut registry = store.load().await.ok()?;
            registry.find_by_id(id.as_str())?.agent_name()?.to_owned()
        };
        trogonai_harness_subagent::model_contract::validate_request(
            trogonai_harness_subagent::model_contract::RequestInput::Message(
                trogonai_harness_subagent::model_contract::MessageInput {
                    agent,
                    instructions: None,
                    message: content.clone(),
                    model: None,
                    effort: None,
                },
            ),
        )
        .ok()
    }

    /// Attaches the active turn route that receives managed feedback.
    pub fn attach_managed_steering(
        &self,
        child_id: &SessionId,
        work_id: &str,
        steering: std::rc::Rc<dyn trogonai_harness_subagent::managed_owner::ActiveSteering>,
    ) -> bool {
        self.managed.attach_active_steering(child_id, work_id, steering)
    }

    /// Waits for one admitted child to settle, publishing live status while it runs.
    async fn observe_managed_state(
        &self,
        child_id: &SessionId,
        work_id: &str,
        defaults: &trogonai_harness_subagent::tool_host::options::Defaults,
        options: &ExecuteOptions<'_>,
        pending_steering: impl Fn() -> bool,
    ) -> Result<ManagedExecutionResult, ManagedRuntimeError> {
        let mut status = StatusPublisher::with_fallback(defaults);
        let now_ms = || UnixMillis::from_system_time(self.host.clock.now()).unwrap_or(options.timestamp_ms);
        status.tick(Snapshot::default(), now_ms());
        publish_progress_sample(options.progress, &status, Snapshot::default());

        loop {
            if self.host.cancel.is_cancelled() {
                return Err(match self.managed.cancel(child_id) {
                    Ok(
                        trogonai_harness_subagent::managed_owner::CancelOutcome::Requested
                        | trogonai_harness_subagent::managed_owner::CancelOutcome::AlreadyCancelled,
                    ) => ManagedRuntimeError::Cancelled,
                    Ok(trogonai_harness_subagent::managed_owner::CancelOutcome::AlreadySettled)
                    | Err(trogonai_harness_subagent::managed_owner::CancelError::AlreadySettling) => {
                        ManagedRuntimeError::StopTooLate
                    }
                    Err(trogonai_harness_subagent::managed_owner::CancelError::ChildUnavailable) => {
                        ManagedRuntimeError::StateUnavailable
                    }
                });
            }
            if let Some(result) = self.take_captured(child_id, work_id) {
                return Ok(result);
            }

            let observation = {
                let mut store = self
                    .managed_persistence
                    .open_records(&self.root_id)
                    .await
                    .map_err(|_| ManagedRuntimeError::StateUnavailable)?;
                self.managed
                    .wait(
                        store.as_mut(),
                        child_id,
                        Duration::from_millis(TERMINAL_WAIT_PULSE_MS),
                        self.host.clock.as_ref(),
                        self.host.timer,
                        self.host.cancel,
                    )
                    .await
            };

            match observation {
                Ok(observation) => {
                    if let Some(result) = self.take_captured(child_id, work_id) {
                        return Ok(result);
                    }
                    if managed_work_still_running(observation.phase) {
                        status.tick(observation.metrics, now_ms());
                        publish_progress_sample(options.progress, &status, observation.metrics);
                        if pending_steering() {
                            let mut pending = encode_steering_pending(child_id, work_id);
                            if status.has_sink() {
                                attach_status_presentation(&mut pending, status.current(observation.metrics));
                            }
                            return Ok(pending);
                        }
                        continue;
                    }
                    let assistant_text =
                        managed_result_text(self.managed_persistence.as_ref(), self.host, child_id, work_id).await;
                    let mut result = complete_managed_result(&observation, assistant_text.as_deref());
                    let final_status = status.current(observation.metrics);
                    if status.has_sink() {
                        attach_status_presentation(&mut result, final_status.clone());
                    } else if let Some(sink) = options.progress {
                        sink.publish(&final_status);
                        attach_status_presentation(&mut result, final_status);
                    }
                    self.yielded.borrow_mut().remove_yielded(child_id, work_id);
                    return Ok(result);
                }
                Err(error) => {
                    if let Some(result) = self.take_captured(child_id, work_id) {
                        return Ok(result);
                    }
                    if !self.managed.has_running_child(child_id) {
                        let mut store = self
                            .managed_persistence
                            .open_records(&self.root_id)
                            .await
                            .map_err(|_| ManagedRuntimeError::StateUnavailable)?;
                        self.managed
                            .cancel_and_join(
                                store.as_mut(),
                                child_id,
                                self.host.clock.as_ref(),
                                self.host.timer,
                                self.host.cancel,
                            )
                            .await;
                        self.yielded.borrow_mut().remove_yielded(child_id, work_id);
                    }
                    return Ok(managed_observation_failure(wait_error_as_observation(error)));
                }
            }
        }
    }
}

/// A one-off `Run` request has no persistent presence; a `Message` request
/// addresses a persistent one, matching each variant's own doc comment.
fn managed_child_mode(request: &ModelRequest) -> Mode {
    match request {
        ModelRequest::Run { .. } => Mode::OneOff,
        ModelRequest::Message { .. } => Mode::Persistent,
    }
}

/// The name a persistent child is addressed by when it validates as a
/// [`SubagentName`], falling back to the same `"managed"` placeholder
/// [`ManagedServices::capture`] already uses for a `configuration` that
/// nothing inspects by name -- a one-off `Run` request carries no name at
/// all, so it always falls back.
/// What the request's own queued entry says: `task` for a one-off `Run`,
/// `message` for a persistent `Message`.
fn managed_child_content(request: &ModelRequest) -> &str {
    match request {
        ModelRequest::Run { task, .. } => task,
        ModelRequest::Message { message, .. } => message,
    }
}

fn managed_child_name(request: &ModelRequest) -> SubagentName {
    let agent = match request {
        ModelRequest::Message { agent, .. } => Some(agent.clone()),
        ModelRequest::Run { .. } => None,
    };
    agent
        .and_then(|agent| SubagentName::new(agent).ok())
        .unwrap_or_else(managed_placeholder_name)
}

#[expect(clippy::expect_used, reason = "\"managed\" satisfies every SubagentName rule")]
fn managed_placeholder_name() -> SubagentName {
    SubagentName::new("managed").expect("\"managed\" satisfies every SubagentName rule")
}

fn publish_progress_sample(
    progress: Option<&dyn trogonai_harness_subagent::tool_host::status_publisher::ProgressSink>,
    status: &StatusPublisher,
    metrics: Snapshot,
) {
    if status.has_sink() {
        return;
    }
    if let Some(sink) = progress {
        sink.publish(&status.current(metrics));
    }
}

fn wait_error_as_observation(error: WaitError) -> ManagedObservationError {
    match error {
        WaitError::ChildUnavailable => ManagedObservationError::ChildUnavailable,
        WaitError::StateUnavailable => ManagedObservationError::StateUnavailable,
    }
}

#[cfg(test)]
mod tests;
