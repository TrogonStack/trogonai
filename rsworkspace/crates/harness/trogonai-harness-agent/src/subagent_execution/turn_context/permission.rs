//! What a child's turn is allowed to do, and what it reports having done.

use trogonai_harness_subagent::communication::{
    ActivityToolName, AppendResult, DeliveryInput, DeliveryPayload, Ledger, MutationError, ToolActivity,
    ToolActivityPhase, stable_tool_activity_id,
};
#[cfg(test)]
use trogonai_harness_subagent::communication_store;

use trogonai_harness_subagent::execution::services::{ActivityReconcileError, history_execution};
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_subagent::work_events::{ApprovalTransition, await_approval, resume_approval};
use trogonai_harness_types::SessionId;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::persisted_result::PersistedToolStatus;
use trogonai_harness_types::time::UnixMillis;

use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_subagent::execution::presentation::LivePresentationSink;
use trogonai_harness_subagent::scheduler_persistence::{ControlScope, IntoLedgerScope, LedgerScope};

use async_trait::async_trait;
use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;
use trogonai_harness_contracts::PermissionTarget;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_permissions::target::{CallTarget, TargetKind};
use trogonai_harness_permissions::{PermissionRequest, PromptResponse, SessionGrant};
use trogonai_harness_subagent::approval_registry::{
    ApprovalCommit, ApprovalWaiter, PersistenceError, RegistryError, ResponseSubmission, ToolRegistration,
};
use trogonai_harness_subagent::authority::ResolveError;
use trogonai_harness_subagent::communication::ToolAuthorityDecision;

use trogonai_harness_types::{ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::WorkspaceRoot;

use crate::runtime_deps::{
    AuthorityUnreadableError, LiveToolAuthorityDecision, LiveToolAuthorityProvider, ResolvedLiveToolAuthority,
    ToolActivityPhase as SeamPhase, ToolActivityRecorder,
};
use crate::subagent_execution::owner::find_delivery_by_id;
use crate::tool_contracts::LiveToolAuthority;
use crate::worker_event::WorkerEvent;
use crate::worker_runtime::{PermissionCommitFailedError, WorkerRuntime};
use crate::worker_state::PermissionSubmissionResult;

use super::TurnContext;

/// Writes down the endings of the tool calls whose beginnings were recorded,
/// answering how many were missing.
///
/// A child that stopped between reporting a call and reporting its answer
/// leaves the record saying the call is still running. The session history
/// knows how each one ended, so the endings are derived from there rather than
/// invented: what each ending is called is derived from the child, the work,
/// the call and the phase, and when it happened is copied from the beginning
/// rather than read from a clock. Both together are what make this safe to
/// repeat after an interrupted or indeterminate write.
///
/// Only the newest turn that has anything to do with this unit of work is
/// repaired. Older turns belong to work that already ended, and their endings
/// were written down when it did.
///
/// The caller holds the communication record's lock, as the `_locked` suffix
/// says here and at [`reconcile_terminals_locked`]. Both loads and the save
/// happen under it.
///
/// [`reconcile_terminals_locked`]: trogonai_harness_subagent::communication_manager::reconcile_terminals_locked
///
/// # Errors
///
/// [`ActivityReconcileError::Load`] or [`ActivityReconcileError::Save`] when
/// the record would not be read or written, and
/// [`ActivityReconcileError::Mutation`] when an ending is not one the record
/// would hold.
pub async fn reconcile_tool_activity_locked(
    store: &mut dyn trogonai_harness_subagent::scheduler_persistence::LedgerRecords,
    child_id: &SessionId,
    work_id: Option<&OperationId>,
    history: &[HistoryTurn],
) -> Result<usize, ActivityReconcileError> {
    let Some(work_id) = work_id else {
        return Ok(0);
    };
    if history.is_empty() {
        return Ok(0);
    }
    let Some(mut ledger) = store.load_optional().await? else {
        return Ok(0);
    };
    let repaired = repair_recorded_endings(&mut ledger, child_id, work_id, history)?;
    if repaired != 0 {
        store.save(&ledger).await?;
    }
    Ok(repaired)
}

/// The walk itself, over a record already in hand.
///
/// Split out from [`reconcile_tool_activity_locked`] so that what the repair decides is
/// separable from where the record was read and written.
fn repair_recorded_endings(
    ledger: &mut Ledger,
    child_id: &SessionId,
    work_id: &OperationId,
    history: &[HistoryTurn],
) -> Result<usize, MutationError> {
    let mut repaired = 0;
    for turn in history.iter().rev() {
        let Some(execution) = history_execution(turn) else {
            continue;
        };
        let mut matched_work = false;
        for result in execution.tool_steps.iter().flat_map(|step| step.tool_results.iter()) {
            let started_id = stable_tool_activity_id(
                child_id.as_str(),
                work_id.as_str(),
                result.call.as_str(),
                ToolActivityPhase::Started,
            );
            let Some((target_id, timestamp_ms)) = find_delivery_by_id(ledger.deliveries(), &started_id)
                .map(|started| (started.target_id.clone(), started.timestamp_ms))
            else {
                continue;
            };
            matched_work = true;
            let phase = match result.status {
                PersistedToolStatus::Success => ToolActivityPhase::Succeeded,
                PersistedToolStatus::Failure => ToolActivityPhase::Failed,
                PersistedToolStatus::Denied => ToolActivityPhase::Denied,
            };
            let tool_name =
                ActivityToolName::new(result.tool_name.as_str()).map_err(|_| MutationError::InvalidDelivery)?;
            let appended = ledger.append_delivery(DeliveryInput {
                id: stable_tool_activity_id(child_id.as_str(), work_id.as_str(), result.call.as_str(), phase),
                source_id: child_id.clone(),
                target_id,
                work_id: Some(work_id.clone()),
                operation_id: None,
                operation_identity_admitted: false,
                timestamp_ms,
                payload: DeliveryPayload::ToolActivity(ToolActivity { tool_name, phase }),
            })?;
            if matches!(appended, AppendResult::Appended(_)) {
                repaired += 1;
            }
        }
        if matched_work {
            break;
        }
    }
    Ok(repaired)
}

/// Which way a piece of work is being moved across the approval boundary.
///
/// Naming those two is the same thing said in a type, and it is said where the call is written
/// rather than where it arrives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalWorkMove {
    /// The work stops, because a person has to answer something first.
    ToAwaitingApproval,
    /// The work that was waiting on a person runs again.
    ToRunning,
}

/// What moving a piece of work across the approval boundary ran into.
///
/// Widening that to the union would make the caller handle answers this cannot give.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum ApprovalWorkError {
    /// This turn has no child, so there is no record to move the work in.
    #[error("this turn has no child attached")]
    ChildNotAttached,
    /// Somebody cancelled the work first, or it is not where this move starts.
    #[error("that work is gone, or is not where this move starts from")]
    StaleRequest,
    /// The record would not be read or written.
    #[error("the move could not be written down")]
    CommitFailed,
}

/// Moves one queued piece of work across the approval boundary in `store`.
///
/// Split from [`TurnContext::transition_approval_work`] for the same reason
/// `repair_recorded_endings` is split from its caller: what the move decides
/// is separable from which turn asked for it, and a test of the decision should
/// not have to build a session to reach it.
///
/// Both directions are idempotent, and both are asked for by a caller that may
/// be woken more than once for one answer, so a record that already says what
/// was asked is a success that writes nothing. A record that says the work was
/// cancelled, or that has no such work in it, is refused rather than moved: an
/// answer arriving for work that already ended must not restart it.
///
/// The lock is held across the load and the save, so the move is decided
/// against the record it is written back onto.
///
/// # Errors
///
/// [`ApprovalWorkError::StaleRequest`] when the work ended or was never queued,
/// and [`ApprovalWorkError::CommitFailed`] when the record would not be locked,
/// read or written.
pub async fn move_queued_work(
    store: &mut dyn ControlScope,
    host: &SessionHost<'_>,
    work_id: &OperationId,
    target: ApprovalWorkMove,
    timestamp_ms: UnixMillis,
) -> Result<(), ApprovalWorkError> {
    let _lock = store
        .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
        .await
        .map_err(|_| ApprovalWorkError::CommitFailed)?;
    let mut record = store.load().await.map_err(|_| ApprovalWorkError::CommitFailed)?;
    let moved = match target {
        ApprovalWorkMove::ToAwaitingApproval => await_approval(&mut record, work_id, timestamp_ms),
        ApprovalWorkMove::ToRunning => resume_approval(&mut record, work_id, timestamp_ms),
    }
    .map_err(|_| ApprovalWorkError::CommitFailed)?;
    match moved {
        ApprovalTransition::Changed => store.save(&record).await.map_err(|_| ApprovalWorkError::CommitFailed),
        ApprovalTransition::AlreadyInState => Ok(()),
        ApprovalTransition::CancellationWon | ApprovalTransition::StaleWork => Err(ApprovalWorkError::StaleRequest),
    }
}

impl TurnContext<'_> {
    /// Moves this turn's queued work across the approval boundary.
    ///
    /// What the move comes to is [`move_queued_work`]; what this adds is the
    /// turn's own identity, which the model never gets to choose.
    ///
    /// # Errors
    ///
    /// [`ApprovalWorkError::ChildNotAttached`] when this turn has no child, and
    /// otherwise whatever [`move_queued_work`] refused with.
    pub async fn transition_approval_work(
        &mut self,
        work_id: &OperationId,
        target: ApprovalWorkMove,
        timestamp_ms: UnixMillis,
    ) -> Result<(), ApprovalWorkError> {
        let host = self.session.host;
        // Reaching for the hold twice is what keeps that order, since the borrow it hands back
        // outlives the second question.
        self.child_capability().map_err(|_| ApprovalWorkError::CommitFailed)?;
        self.child_id.as_ref().ok_or(ApprovalWorkError::ChildNotAttached)?;
        let mut capability = self.child_capability().map_err(|_| ApprovalWorkError::CommitFailed)?;
        move_queued_work(capability.as_mut(), host, work_id, target, timestamp_ms).await
    }
}

/// What registering one approval for this turn ran into.
///
/// Those two sets overlap in name and not in meaning: the registry's `StaleRequest` is a waiter
/// that has gone, and this one is a turn with no queued work left to block. Keeping them apart
/// is what lets a caller tell a turn that arrived too late from a registry that would not take
/// the route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RegisterApprovalError {
    /// This turn was built without a registry to register into.
    #[error("this turn has no approval registry")]
    RegistryClosed,
    /// This turn has no child, so there is nobody the approval belongs to.
    #[error("this turn is not attached to a child")]
    ChildNotAttached,
    /// This turn is running no queued work, so there is nothing to block.
    #[error("this turn is running no queued work")]
    StaleRequest,
    /// What this child may do could not be read.
    #[error("what this child may do could not be read: {0}")]
    AuthorityUnreadable(#[from] ResolveError),
    /// The work could not be moved across the approval boundary.
    #[error("the queued work could not be held for a person: {0}")]
    WorkNotHeld(#[from] ApprovalWorkError),
    /// The registry refused the approval.
    #[error("the approval could not be registered: {0}")]
    NotRegistered(#[from] RegistryError),
}

/// The turn an approval would wake, as the registry holds it.
///
/// It owns its tracer for the same reason the recorder owns its capability: both
/// runtime calls a waiter makes take a `&Tracer`, and the turn's is borrowed from
/// its host for less time than the waiter lives. The handle must be the one the
/// turn's host carries, which [`TurnContext::tracer`] says why.
pub struct TurnWaiter {
    worker: Rc<RefCell<WorkerRuntime>>,
    tracer: Arc<Tracer>,
}

impl TurnWaiter {
    /// A waiter that wakes `worker`, tracing what it does into `tracer`.
    #[must_use]
    pub const fn new(worker: Rc<RefCell<WorkerRuntime>>, tracer: Arc<Tracer>) -> Self {
        Self { worker, tracer }
    }

    /// Why an answer numbered `expected_request_id` would not be taken, when it
    /// would not be.
    ///
    /// Asked before the commit rather than only after it, because the runtime's own check runs
    /// after the write and a write for a question nobody is asking any more is a durable record
    /// of an answer to nothing.
    fn settled_without_asking(&self, expected_request_id: u64) -> Option<ResponseSubmission> {
        let worker = self.worker.borrow();
        match worker.snapshot_state().pending_permission {
            None => Some(ResponseSubmission::NoPending),
            Some(pending) if pending.request_id() == expected_request_id => None,
            Some(_) => Some(ResponseSubmission::Stale),
        }
    }
}

impl fmt::Debug for TurnWaiter {
    /// Names the waiter and nothing it is holding.
    ///
    /// The registry traces a route by this, and a runtime mid-turn holds the
    /// prompts and the pending question, none of which belongs in a log line.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TurnWaiter")
    }
}

#[async_trait(?Send)]
impl ApprovalWaiter for TurnWaiter {
    async fn submit_response_after_commit(
        &self,
        expected_request_id: u64,
        response: PromptResponse,
        commit: ApprovalCommit<'_>,
    ) -> Result<ResponseSubmission, PersistenceError> {
        if let Some(settled) = self.settled_without_asking(expected_request_id) {
            return Ok(settled);
        }
        commit().await?;
        // The write has already happened, so the runtime is told there is
        // nothing further to commit. Its `PermissionCommit` seam is synchronous
        // and this one is not, which is the whole reason the order is split
        // here rather than handed down.
        let submitted = self.worker.borrow_mut().submit_permission_response_after_commit(
            expected_request_id,
            response,
            None,
            self.tracer.as_ref(),
        );
        match submitted {
            Ok(PermissionSubmissionResult::Accepted) => Ok(ResponseSubmission::Accepted),
            Ok(PermissionSubmissionResult::Stale) => Ok(ResponseSubmission::Stale),
            Ok(PermissionSubmissionResult::NoPending) => Ok(ResponseSubmission::NoPending),
            Err(PermissionCommitFailedError::CommitFailed) => Err(PersistenceError::CommitFailed),
            Err(PermissionCommitFailedError::CapacityExceeded) => Err(PersistenceError::CapacityExceeded),
        }
    }

    fn cancel_approval_turn(&self) {
        self.worker.borrow_mut().cancel_approval_turn(self.tracer.as_ref());
    }
}

impl TurnContext<'_> {
    /// Registers one unresolved approval for the work this turn is running.
    ///
    /// Which child, which root and which work the approval belongs to are read
    /// from the turn, never from the request: a model that could name any of
    /// them could register an approval against somebody else's tree.
    ///
    /// The work is held for a person before the registry is told, and put back
    /// to running if the registry refuses, so the record never says a turn is
    /// waiting on an approval that was never registered.
    ///
    /// # Errors
    ///
    /// See [`RegisterApprovalError`].
    pub async fn register_approval(
        &mut self,
        stable_request_id: OperationId,
        request: &PermissionRequest,
        grants: Vec<SessionGrant>,
        timestamp_ms: UnixMillis,
    ) -> Result<(), RegisterApprovalError> {
        if self.approval_registry.is_none() {
            return Err(RegisterApprovalError::RegistryClosed);
        }
        let child_id = self
            .child_id()
            .cloned()
            .ok_or(RegisterApprovalError::ChildNotAttached)?;
        let work_id = self
            .active_work_id()
            .and_then(|work| OperationId::new(work.as_str()).ok())
            .ok_or(RegisterApprovalError::StaleRequest)?;
        let root_id = self.resolve_live_authority().await?.root_id().clone();
        let tracer = self.session.host.tracer;
        let waiter: Rc<dyn ApprovalWaiter> = Rc::new(TurnWaiter::new(
            Rc::clone(self.worker_runtime()),
            Arc::clone(self.tracer()),
        ));

        self.transition_approval_work(&work_id, ApprovalWorkMove::ToAwaitingApproval, timestamp_ms)
            .await?;

        let registered = match self.approval_registry.as_mut() {
            Some(registry) => {
                registry
                    .register_tool(
                        tracer,
                        ToolRegistration {
                            stable_request_id,
                            child_id,
                            root_id,
                            work_id: work_id.clone(),
                            request,
                            grants,
                            worker: waiter,
                            timestamp_ms,
                        },
                    )
                    .await
            }
            None => Err(RegistryError::RegistryClosed),
        };
        if let Err(refused) = registered {
            self.transition_approval_work(&work_id, ApprovalWorkMove::ToRunning, timestamp_ms)
                .await?;
            return Err(refused.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod approval_work_tests;

/// Why a turn could not write down what one of its tool calls was doing.
///
/// These are the three states a caller could tell apart if it looked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RecordActivityError {
    /// The turn is not attached to a child, so there is no record to write in.
    #[error("this turn has no child attached")]
    ChildNotAttached,
    /// The turn is not running any queued work, so the report belongs to
    /// nothing.
    #[error("this turn is not running any queued work")]
    StaleRequest,
    /// The child's communication record would not be read or written.
    #[error("the report could not be written down")]
    CommitFailed,
}

/// Reads a child's live authority on behalf of one turn.
///
/// The borrow says the same thing with the type kept, and it is why this is a separate value
/// rather than an `impl` on the turn: the trait's `resolve` takes `&self`, so what it borrows
/// must be the turn rather than be it.
#[derive(Clone, Copy)]
pub struct TurnAuthorityProvider<'turn, 'session> {
    turn: &'turn TurnContext<'session>,
}

#[async_trait(?Send)]
impl LiveToolAuthorityProvider for TurnAuthorityProvider<'_, '_> {
    async fn resolve(
        &self,
        call: &ToolCall,
        workspace_root: &WorkspaceRoot,
        target: &str,
        target_kind: PermissionTarget,
    ) -> Result<ResolvedLiveToolAuthority, AuthorityUnreadableError> {
        self.turn
            .resolve_live_tool_action(call, workspace_root, target, target_kind)
            .await
    }
}

impl<'session> TurnContext<'session> {
    /// Where this turn's authority is read from, once per action.
    #[must_use]
    pub const fn live_tool_authority_provider(&self) -> TurnAuthorityProvider<'_, 'session> {
        TurnAuthorityProvider { turn: self }
    }

    /// What this turn's child may do with one call against one target.
    ///
    /// A failure is not reported as an [`LiveToolAuthorityDecision::Unavailable`]
    /// answer, which is what an earlier shape of this did. That answer carries
    /// an authority beside it and there is none to carry: the only constructor
    /// for an empty [`LiveToolAuthority`] leaves the permission mode at
    /// `Yolo`, so a failed reading would leave an authority that asks about
    /// nothing sitting where the next reader of any field but the generation
    /// would find it.
    ///
    /// The tool availability is asked about under `call.name`, the name the model wrote, and
    /// not under the name the call is judged as.
    ///
    /// # Errors
    ///
    /// [`AuthorityUnreadableError`] when this turn's authority could not be read.
    pub async fn resolve_live_tool_action(
        &self,
        call: &ToolCall,
        workspace_root: &WorkspaceRoot,
        target: &str,
        target_kind: PermissionTarget,
    ) -> Result<ResolvedLiveToolAuthority, AuthorityUnreadableError> {
        let snapshot = self.resolve_live_authority().await.map_err(AuthorityUnreadableError)?;
        let view = snapshot.view();
        let decision = view.decide(
            workspace_root,
            &call.name,
            &CallTarget::new(target),
            TargetKind::from(target_kind),
        );
        let named = |tools: &[ToolName]| -> Vec<String> { tools.iter().map(|tool| tool.as_str().to_owned()).collect() };
        Ok(ResolvedLiveToolAuthority {
            authority: LiveToolAuthority {
                generation: view.generation,
                root_id: view.root_id.as_str().to_owned(),
                tools: named(view.tools),
                integrations: named(view.integrations),
                rules: view.rules.clone(),
                grants: view.grants.clone(),
                permission_state: Some(Arc::new(snapshot.permission_state().clone())),
                permission_mode: view.permission_mode,
            },
            decision: match decision {
                ToolAuthorityDecision::Allow => LiveToolAuthorityDecision::Allow,
                ToolAuthorityDecision::Ask => LiveToolAuthorityDecision::Ask,
                ToolAuthorityDecision::Deny => LiveToolAuthorityDecision::Deny,
                ToolAuthorityDecision::Unavailable => LiveToolAuthorityDecision::Unavailable,
            },
        })
    }
}

impl<'session> TurnContext<'session> {
    /// Where this turn's tool-call reports are written down, opened once for
    /// one queued turn rather than resolved fresh per report.
    ///
    /// `capability` is the caller's own hold on the child's communication
    /// branch, already opened through
    /// [`SessionStore::open_subagent_control_writable`] before this turn's
    /// deps are assembled; see [`ChildActivityRecorder`] for why that hold is
    /// narrower than [`TurnContext::child_capability`] and why the recorder
    /// owns it outright rather than borrowing it.
    ///
    /// The value this returns does not borrow `self`: `host` is read out of
    /// `self.session`, a `Copy` field that already lives for `'session`, so
    /// the recorder's lifetime is the session's rather than this call's. A
    /// caller may hold the result alongside any other borrow of this turn,
    /// including a `&mut` one.
    ///
    /// # Errors
    ///
    /// See [`RecordActivityError`].
    ///
    /// [`SessionStore::open_subagent_control_writable`]:
    ///     trogonai_harness_session::store::SessionStore::open_subagent_control_writable
    pub async fn tool_activity_recorder(
        &self,
        capability: impl IntoLedgerScope,
    ) -> Result<ChildActivityRecorder<'session>, RecordActivityError> {
        let child_id = self.child_id.clone().ok_or(RecordActivityError::ChildNotAttached)?;
        let Some(active) = self.active_work_id.as_ref() else {
            return Err(RecordActivityError::StaleRequest);
        };
        let work_id = OperationId::new(active.as_str()).map_err(|_| RecordActivityError::CommitFailed)?;
        let root_id = self
            .resolve_live_authority()
            .await
            .map_err(|_| RecordActivityError::CommitFailed)?
            .root_id()
            .clone();
        let recorder = ChildActivityRecorder::new(
            RecordedWork {
                child_id,
                root_id,
                work_id,
            },
            self.session.host,
            capability,
        );
        Ok(match self.live_presentation {
            Some(sink) => recorder.showing(sink),
            None => recorder,
        })
    }
}

impl TurnContext<'_> {
    /// Writes down that one of this turn's tool calls reached one phase.
    ///
    /// Shown first and filed second, so a child whose record will not take the
    /// report has still shown the person what it is doing.
    ///
    /// Repeating a report writes nothing the second time: what the report is
    /// called is derived from the child, the work, the call and the phase, so
    /// the record recognises it and answers with the sequence it already has.
    ///
    /// Nothing here writes anything the authority is read from, and the lock is over the
    /// communication record alone, so the order only decides which of the two a caller waits on
    /// first.
    ///
    /// A store here borrows the child's hold for as long as it lives, so it cannot be a field
    /// on the turn, and deriving it is the only shape that hold admits.
    ///
    /// # Errors
    ///
    /// See [`RecordActivityError`].
    pub async fn record_tool_activity(
        &mut self,
        call_id: &ToolCallId,
        tool_name: &ToolName,
        phase: ToolActivityPhase,
    ) -> Result<(), RecordActivityError> {
        if let Some(sink) = self.live_presentation {
            sink.append_tool(tool_name, phase);
        }
        let child_id = self.child_id.clone().ok_or(RecordActivityError::ChildNotAttached)?;
        let Some(active) = self.active_work_id.as_ref() else {
            return Err(RecordActivityError::StaleRequest);
        };
        let work_id = OperationId::new(active.as_str()).map_err(|_| RecordActivityError::CommitFailed)?;
        let root_id = self
            .resolve_live_authority()
            .await
            .map_err(|_| RecordActivityError::CommitFailed)?
            .root_id()
            .clone();
        let named = ActivityToolName::new(tool_name.as_str()).map_err(|_| RecordActivityError::CommitFailed)?;
        let write = self.session;
        let now = UnixMillis::from_system_time(write.host.clock.now()).ok_or(RecordActivityError::CommitFailed)?;
        let mut capability = self.child_ledger().map_err(|_| RecordActivityError::CommitFailed)?;
        commit_tool_activity(
            capability.as_mut(),
            write.host,
            ToolActivityReport {
                child_id: &child_id,
                root_id: &root_id,
                work_id: &work_id,
                call_id,
                tool_name: named,
                phase,
                timestamp_ms: now,
            },
        )
        .await
    }
}

/// One report of a tool call reaching a phase, with every identity settled.
///
/// The model chooses none of these: the child, the root and the work come from
/// the turn's own runtime identity, which is what makes the report's name
/// unforgeable.
struct ToolActivityReport<'report> {
    child_id: &'report SessionId,
    root_id: &'report SessionId,
    work_id: &'report OperationId,
    call_id: &'report ToolCallId,
    tool_name: ActivityToolName,
    phase: ToolActivityPhase,
    timestamp_ms: UnixMillis,
}

/// Writes one report into the child's communication record, lock already held.
///
/// Answers whether anything was written: a repeat of a report the record
/// already holds writes nothing and answers `false`.
async fn file_tool_activity(
    store: &mut dyn trogonai_harness_subagent::scheduler_persistence::LedgerRecords,
    report: ToolActivityReport<'_>,
) -> Result<bool, RecordActivityError> {
    let mut ledger = store
        .load_optional()
        .await
        .map_err(|_| RecordActivityError::CommitFailed)?
        .unwrap_or_else(|| Ledger::new(report.child_id.clone()));
    if !append_tool_activity(&mut ledger, report)? {
        return Ok(false);
    }
    store
        .save(&ledger)
        .await
        .map_err(|_| RecordActivityError::CommitFailed)?;
    Ok(true)
}

/// The append itself, over a record already in hand.
///
/// Split from [`file_tool_activity`] the way [`repair_recorded_endings`] is
/// split from [`reconcile_tool_activity_locked`], so what is written down can
/// be tested without a session to read the record out of.
fn append_tool_activity(ledger: &mut Ledger, report: ToolActivityReport<'_>) -> Result<bool, RecordActivityError> {
    let appended = ledger
        .append_delivery(DeliveryInput {
            id: stable_tool_activity_id(
                report.child_id.as_str(),
                report.work_id.as_str(),
                report.call_id.as_str(),
                report.phase,
            ),
            source_id: report.child_id.clone(),
            target_id: report.root_id.clone(),
            work_id: Some(report.work_id.clone()),
            operation_id: None,
            operation_identity_admitted: false,
            timestamp_ms: report.timestamp_ms,
            payload: DeliveryPayload::ToolActivity(ToolActivity {
                tool_name: report.tool_name,
                phase: report.phase,
            }),
        })
        .map_err(|_| RecordActivityError::CommitFailed)?;
    Ok(matches!(appended, AppendResult::Appended(_)))
}

/// Who one report is from, on whose behalf, and for which unit of work.
///
/// The three travel together because two of them are [`SessionId`] and putting
/// them in a row as bare arguments makes a swap of the child and the root a
/// compiling mistake. Nothing here is chosen by a model: they come from the
/// turn's own runtime identity, which is what makes a report's name
/// unforgeable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedWork {
    /// The child whose record the reports are written into.
    pub child_id: SessionId,
    /// The session the child answers to, which every report is addressed to.
    pub root_id: SessionId,
    /// The queued work the reported calls belong to.
    pub work_id: OperationId,
}

/// Writes down what one child's tool calls are doing, holding its own way in.
///
/// [`ToolActivityRecorder::record`] takes `&self` and a write needs `&mut` on
/// the hold it writes through, so something here has to be an interior
/// mutation. It is this hold rather than the turn's: a [`RefCell`] over a
/// turn-wide value would put a live borrow guard across every `await` inside a
/// write, and there are three of them. What is inside the cell is the hold
/// itself, taken out before the first `await` and put back after the last, so
/// no guard is alive while anything is suspended.
///
/// The hold is the caller's to open and to take back, and
/// [`SessionStore::open_subagent_control_writable`] is what opens one: it
/// reaches the one branch a child's records live in and can never become
/// authority over the session. That is a narrower hold than the turn's own,
/// which is the point of the recorder owning one rather than borrowing it.
///
/// The turn resolves the authority once per report and this settles the root
/// when the recorder is built. A recorder belongs to one unit of work, so the
/// answer cannot change under it; a caller that needs a fresh reading builds a
/// fresh recorder.
///
/// [`SessionStore::open_subagent_control_writable`]:
///     trogonai_harness_session::store::SessionStore::open_subagent_control_writable
pub struct ChildActivityRecorder<'record> {
    work: RecordedWork,
    host: &'record SessionHost<'record>,
    live_presentation: Option<&'record dyn LivePresentationSink<WorkerEvent>>,
    capability: RefCell<Option<Box<dyn LedgerScope>>>,
}

impl fmt::Debug for ChildActivityRecorder<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChildActivityRecorder")
            .field("work", &self.work)
            .field("holding", &self.capability.borrow().is_some())
            .finish_non_exhaustive()
    }
}

impl<'record> ChildActivityRecorder<'record> {
    /// A recorder for `work`, writing through `capability`.
    #[must_use]
    pub fn new(work: RecordedWork, host: &'record SessionHost<'record>, capability: impl IntoLedgerScope) -> Self {
        let capability = capability.into_ledger_scope(work.child_id.clone());
        Self {
            work,
            host,
            live_presentation: None,
            capability: RefCell::new(Some(capability)),
        }
    }

    /// Shows every report to whoever is watching, as well as filing it.
    ///
    /// Presentation only, and it happens first: a child whose record will not
    /// take the report has still shown the person what it is doing.
    #[must_use]
    pub const fn showing(mut self, sink: &'record dyn LivePresentationSink<WorkerEvent>) -> Self {
        self.live_presentation = Some(sink);
        self
    }

    /// The cell the hold lives in, so a test can empty it the way an unwind
    /// part-way through a write would.
    #[cfg(test)]
    const fn hold(&self) -> &RefCell<Option<Box<dyn LedgerScope>>> {
        &self.capability
    }

    /// Gives the hold back, if a write in flight did not take it away.
    ///
    /// Answers `None` when a write was dropped part-way through, which is the
    /// same state every later report answers [`RecordActivityError::ChildNotAttached`]
    /// from.
    #[must_use]
    pub fn into_capability(self) -> Option<Box<dyn LedgerScope>> {
        self.capability.into_inner()
    }

    /// Writes down that one of this work's tool calls reached one phase.
    ///
    /// Repeating a report writes nothing the second time: what the report is
    /// called is derived from the child, the work, the call and the phase, so
    /// the record recognises it and answers with the sequence it already has.
    ///
    /// This is what [`ToolActivityRecorder::record`] runs. The trait has no
    /// error channel, matching a reference whose caller discards the one it
    /// has, so this exists beside it for a caller that would look.
    ///
    /// # Errors
    ///
    /// See [`RecordActivityError`].
    pub async fn try_record(
        &self,
        call_id: &ToolCallId,
        tool_name: &ToolName,
        phase: SeamPhase,
    ) -> Result<(), RecordActivityError> {
        let phase = filed_phase(phase);
        if let Some(sink) = self.live_presentation {
            sink.append_tool(tool_name, phase);
        }
        let named = ActivityToolName::new(tool_name.as_str()).map_err(|_| RecordActivityError::CommitFailed)?;
        let now = UnixMillis::from_system_time(self.host.clock.now()).ok_or(RecordActivityError::CommitFailed)?;
        let mut loan = CapabilityLoan::take(&self.capability).ok_or(RecordActivityError::ChildNotAttached)?;
        let capability = loan.capability().ok_or(RecordActivityError::ChildNotAttached)?;
        commit_tool_activity(
            capability.as_mut(),
            self.host,
            ToolActivityReport {
                child_id: &self.work.child_id,
                root_id: &self.work.root_id,
                work_id: &self.work.work_id,
                call_id,
                tool_name: named,
                phase,
                timestamp_ms: now,
            },
        )
        .await
    }
}

#[async_trait(?Send)]
impl ToolActivityRecorder for ChildActivityRecorder<'_> {
    async fn record(
        &self,
        call_id: &ToolCallId,
        tool_name: &ToolName,
        phase: SeamPhase,
    ) -> Result<(), RecordActivityError> {
        self.try_record(call_id, tool_name, phase).await
    }
}

/// The same four phases, spelled the way the record writes them down.
///
/// [`crate::runtime_deps`] declares its own copy of this enum even though it
/// already depends on the crate that owns the one a report is built from. The
/// duplicate is not this file's to remove, so the two are matched here rather
/// than the seam's copy being reached for further in.
const fn filed_phase(phase: SeamPhase) -> ToolActivityPhase {
    match phase {
        SeamPhase::Started => ToolActivityPhase::Started,
        SeamPhase::Succeeded => ToolActivityPhase::Succeeded,
        SeamPhase::Failed => ToolActivityPhase::Failed,
        SeamPhase::Denied => ToolActivityPhase::Denied,
    }
}

/// The hold, out of its cell for the length of one write and put back after.
///
/// Putting it back is a [`Drop`], not a line at the end of the write, so a
/// write whose future is dropped while it is waiting for the record's lock
/// leaves the recorder able to write the next report, including after panic
/// unwinding.
struct CapabilityLoan<'hold> {
    cell: &'hold RefCell<Option<Box<dyn LedgerScope>>>,
    held: Option<Box<dyn LedgerScope>>,
}

impl<'hold> CapabilityLoan<'hold> {
    /// Takes the hold out of `cell`, or answers `None` when it is not there.
    fn take(cell: &'hold RefCell<Option<Box<dyn LedgerScope>>>) -> Option<Self> {
        let held = cell.borrow_mut().take()?;
        Some(Self { cell, held: Some(held) })
    }

    /// The hold itself, borrowed for as long as the loan is.
    fn capability(&mut self) -> Option<&mut Box<dyn LedgerScope>> {
        self.held.as_mut()
    }
}

impl Drop for CapabilityLoan<'_> {
    fn drop(&mut self) {
        *self.cell.borrow_mut() = self.held.take();
    }
}

/// Files one report under the communication record's lock and lets it go.
///
/// Both callers take the lock over the communication record alone, and nothing
/// they write is read from anywhere else, so this holds it for one load and one
/// save and no longer.
async fn commit_tool_activity(
    capability: &mut dyn LedgerScope,
    host: &SessionHost<'_>,
    report: ToolActivityReport<'_>,
) -> Result<(), RecordActivityError> {
    let store = capability;
    let lock = store
        .acquire_lock(host.clock.as_ref(), host.timer, host.cancel)
        .await
        .map_err(|_| RecordActivityError::CommitFailed)?;
    let filed = file_tool_activity(store, report).await;
    drop(lock);
    filed.map(|_| ())
}

#[cfg(test)]
mod tool_activity_tests;

#[cfg(test)]
mod child_activity_recorder_tests;

/// [`TurnContext::tool_activity_recorder`] over a real session and a real
/// ancestry, the way [`register_approval_tests`] covers
/// [`TurnContext::register_approval`].
///
/// The session and authority fixtures are [`super::super::tests`]'s and
/// [`approval_work_tests`]'s, borrowed for the same reason
/// [`register_approval_tests`] borrows them rather than building a second
/// notion of a running child.
#[cfg(test)]
mod tool_activity_recorder_tests;

#[cfg(test)]
mod turn_waiter_tests;

/// [`TurnContext::register_approval`] over a real session, a real ancestry and a
/// real registry.
///
/// Nothing below this reaches for a double. The point of the pair of tests is
/// the order of two writes that are hard to tell apart from any single vantage
/// point: the work is held for a person before the registry is told, so a
/// registry that refuses leaves a record saying a turn is waiting on an approval
/// that was never registered unless the rollback puts it back. Only reloading
/// the control record after each outcome separates them.
///
/// The session fixture is [`super::super::tests`]'s and the record fixture is
/// [`super::approval_work_tests`]'s, borrowed rather than copied so that a
/// second, slightly different notion of "a record the runtime could have left behind"
/// cannot drift into this file.
#[cfg(test)]
mod register_approval_tests;

/// A child genuinely blocked on an approval, for tests outside this module.
///
/// An empty registry does not close the gap: `invalidate_child` over one returns `Ok(0)`, which
/// is indistinguishable from the arm never running, so a test built on it passes with the whole
/// arm deleted.
///
/// What closes it is a real pending approval, which is what this hands back.
/// It lives here rather than beside the test because reaching a pending
/// approval means a real session pair, a real ancestry, a control record whose
/// work is running and a real [`DurableRegistry`], and that is this module's
/// subject. Nothing below is a double except the waiter, which records what it
/// is told and answers nothing, because the assertion this exists for is read
/// off the child's ledger rather than off the waiter.
#[cfg(test)]
pub(in crate::subagent_execution) mod approval_fixture;

/// That [`approval_fixture::BlockedChild`] hands back what it says it does.
///
/// The fixture is used from another module, so nothing here would notice if it
/// quietly stopped producing a pending approval. That failure is the exact one
/// it exists to prevent, since a test built on a fixture that registers nothing
/// passes with the arm under test deleted.
#[cfg(test)]
mod approval_fixture_tests;
