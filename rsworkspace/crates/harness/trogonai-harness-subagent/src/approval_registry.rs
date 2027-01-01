//! The approvals a child session is still waiting on.
//!
//! One [`Registry`] sits between the surfaces a person answers an approval on
//! and the durable record that answer has to land in. It holds nothing a reader
//! could be shown: for each outstanding approval it keeps the routing identity
//! (which request, whose child, which waiter is blocked on it) and the bounded
//! preview a listing needs, and every durable byte stays with the ledger behind
//! [`ApprovalPersistence`].
//!
//! The order the two halves happen in is the whole point. An answer becomes
//! visible to the waiter only after the durable commit has succeeded, so a
//! waiter that woke up is a waiter whose answer was written down; and an
//! invalidation that could not be written down leaves a detached, stale route
//! behind for a later retry rather than a route that quietly disappeared. Both
//! of those are why the commit is handed to the waiter as a callback instead of
//! being run beside it.

use std::cell::RefCell;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

use async_trait::async_trait;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_permissions::{PermissionRequest, PromptAnswer, PromptResponse, SessionGrant};
use trogonai_harness_types::{SessionId, UnixMillis};

use crate::communication::{
    AdmissionGrants, ApprovalInput, ApprovalProjection, ApprovalResponse, ApprovalSubject, DeliveryContent,
    IdentityFingerprint, Invalidation, PreparedFingerprint, RelationshipApproval,
};
use crate::name::OperationId;

mod constants;

use constants::TRACE_ID_BYTES;
pub(crate) use constants::TRACE_SCOPE;

/// Why the registry refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum RegistryError {
    /// The registry is not taking waiter routes any more.
    #[error("this registry is not taking approval routes any more")]
    RegistryClosed,
    /// That request id already stands for a different approval.
    #[error("that request id already stands for a different approval")]
    RequestConflict,
    /// Nothing is waiting under that request id.
    #[error("nothing is waiting under that request id")]
    RequestNotFound,
    /// The answer names a child the approval does not belong to.
    #[error("that approval belongs to a different child")]
    WrongChild,
    /// The waiter that asked is no longer the one that would be answered.
    #[error("the waiter that asked for this is gone")]
    StaleRequest,
    /// The answer could not be written down.
    #[error("the answer could not be written down")]
    CommitFailed,
    /// There is no room left to write it down.
    #[error("there is no room left to write that down")]
    CapacityExceeded,
}

/// What answering an approval settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResolveResult {
    /// The answer was taken and the approval is finished with.
    Accepted,
    /// Somebody else got there first, and this answer changed nothing.
    Rejected,
    /// The answer was written down and the relationship change may now run.
    RelationshipReady,
}

/// How a relationship change that was approved ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelationshipCompletion {
    /// It ran.
    Succeeded,
    /// It did not run, and the same approval may be acted on again.
    RetryableFailure,
    /// It did not run, and the approval is spent.
    TerminalFailure,
}

impl RelationshipCompletion {
    /// The spelling this is recorded under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::RetryableFailure => "retryable_failure",
            Self::TerminalFailure => "terminal_failure",
        }
    }
}

/// Why the durable shell refused.
///
/// The two sets say the same two things, so there is one of them here and the round trip goes
/// away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum PersistenceError {
    /// It could not be written down.
    #[error("the durable record could not be written")]
    CommitFailed,
    /// There is no room left to write it down.
    #[error("the durable record has no room left for that")]
    CapacityExceeded,
}

impl PersistenceError {
    /// The spelling this is recorded under.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::CommitFailed => "CommitFailed",
            Self::CapacityExceeded => "CapacityExceeded",
        }
    }
}

impl From<PersistenceError> for RegistryError {
    fn from(error: PersistenceError) -> Self {
        match error {
            PersistenceError::CommitFailed => Self::CommitFailed,
            PersistenceError::CapacityExceeded => Self::CapacityExceeded,
        }
    }
}

/// One approval as the durable shell is offered it.
#[derive(Debug, Clone, Copy)]
pub struct PersistedApproval<'call> {
    /// What is being asked.
    pub input: &'call ApprovalInput,
    /// Whether the operation asking had its identity admitted already.
    pub operation_identity_admitted: bool,
}

/// A commit issued through the registered worker after its grant check.
#[derive(Debug)]
pub struct WorkerResponse<'a> {
    pub(crate) response: &'a ApprovalResponse,
    pub(crate) identity: IdentityFingerprint,
}

/// The durable shell an approval is written through.
///
/// [`Self::commit_response`] must revalidate the child's attachment and
/// lifecycle, and for an answer of [`PromptAnswer::Always`] commit the root
/// grants and the authority generation, before it returns. The registry treats
/// a successful return as "this is written down" and wakes the waiter on it.
// Approval routes and waiters are cooperative and may retain local guest resources.
#[async_trait(?Send)]
pub trait ApprovalPersistence: fmt::Debug {
    /// Writes down one approval that is now waiting on somebody.
    ///
    /// # Errors
    ///
    /// [`PersistenceError`] when the record refused it.
    async fn register(&self, approval: PersistedApproval<'_>) -> Result<(), PersistenceError>;

    /// Writes down the answer somebody gave.
    ///
    /// # Errors
    ///
    /// [`PersistenceError`] when the record refused it.
    async fn commit_response(
        &self,
        response: &ApprovalResponse,
        identity_fingerprint: IdentityFingerprint,
    ) -> Result<(), PersistenceError>;

    /// Commits the response the live waiter accepted.
    ///
    /// # Errors
    ///
    /// Returns the persistence error if the approval no longer matches.
    async fn commit_worker_response(&self, checked: WorkerResponse<'_>) -> Result<(), PersistenceError> {
        self.commit_response(checked.response, checked.identity).await
    }

    /// Retires an approval nobody is going to answer.
    ///
    /// # Errors
    ///
    /// [`PersistenceError`] when the record refused it.
    async fn invalidate(
        &self,
        request_id: &OperationId,
        child_id: &SessionId,
        invalidation: Invalidation,
        timestamp_ms: UnixMillis,
    ) -> Result<(), PersistenceError>;
}

/// What a waiter said about an answer offered to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResponseSubmission {
    /// It took the answer and woke up.
    Accepted,
    /// It is blocked on a different request than the one answered.
    Stale,
    /// It is not blocked on anything.
    NoPending,
}

/// The turn that is blocked on an approval, and can be woken by one.
///
/// No [`Send`] or [`Sync`] bound.
#[async_trait(?Send)]
pub trait ApprovalWaiter: fmt::Debug {
    /// External answers cannot publish a grant while the host still has to review it.
    fn grant_review_pending(&self) -> bool {
        false
    }

    /// Offers an answer, running `commit` before the waiter can see it.
    ///
    /// The answer becomes visible and the waiter wakes only once `commit` has
    /// returned successfully; if it refuses, the answer is discarded and the
    /// waiter stays blocked on the same request.
    ///
    /// # Errors
    ///
    /// Whatever `commit` returned, when `commit` refused.
    async fn submit_response_after_commit(
        &self,
        expected_request_id: u64,
        response: PromptResponse,
        commit: ApprovalCommit<'_>,
    ) -> Result<ResponseSubmission, PersistenceError>;

    /// Denies whatever this turn is blocked on and asks it to stop.
    fn cancel_approval_turn(&self);
}

/// The durable write a waiter runs before it lets the answer through.
///
/// Here it is one borrowed function, and it hands back a future rather than a verdict because
/// the write it stands for is a file write.
pub type ApprovalCommit<'call> =
    &'call (dyn Fn() -> Pin<Box<dyn Future<Output = Result<(), PersistenceError>> + 'call>> + 'call);

/// The waiter one approval would wake, and the request number it is blocked on.
///
/// The share is an [`Rc`] rather than an [`Arc`]. [`ApprovalWaiter`] carries no
/// [`Send`] or [`Sync`] bound, so an atomic count would be paid for on every
/// clone and buy nothing: the only thing it could buy is a share sent to another
/// thread, and a waiter that is not [`Send`] cannot be.
#[derive(Debug, Clone)]
struct WorkerRoute {
    waiter: Rc<dyn ApprovalWaiter>,
    request_id: u64,
}

impl WorkerRoute {
    /// Whether two routes are the same waiter blocked on the same request.
    fn same(left: Option<&Self>, right: Option<&Self>) -> bool {
        match (left, right) {
            (None, None) => true,
            (Some(left), Some(right)) => Rc::ptr_eq(&left.waiter, &right.waiter) && left.request_id == right.request_id,
            _ => false,
        }
    }
}

/// One outstanding approval, as the registry holds it.
#[derive(Debug)]
struct Binding {
    registration: Rc<()>,
    request_id: OperationId,
    child_id: SessionId,
    tool_arguments_preview: Option<String>,
    identity_fingerprint: IdentityFingerprint,
    worker: Option<WorkerRoute>,
    worker_route_detached: bool,
    relationship_resolution_in_flight: bool,
    /// The durable shell has not yet confirmed this approval was written down.
    registration_in_flight: bool,
    /// An answer to this approval is being written down right now.
    response_in_flight: bool,
}

/// One outstanding approval, as a listing is shown it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRoute {
    /// The approval waiting to be answered.
    pub request_id: OperationId,
    /// The child that is waiting on it.
    pub child_id: SessionId,
    /// What the call was going to be given, as untrusted display text.
    pub tool_arguments_preview: Option<String>,
}

/// A bounded page of the approvals still waiting on somebody.
///
/// Only routing identity. Everything durable an approval carries stays with the
/// ledger, which is what makes this safe to hand to a listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRouteSnapshot {
    /// The generation the registry was at when this was taken.
    pub revision: u64,
    /// How many approvals are waiting in all.
    pub total: usize,
    /// Where in that list this page starts.
    pub offset: usize,
    /// Where the page before this one starts, when there is one.
    pub previous_offset: Option<usize>,
    /// Where the page after this one starts, when there is one.
    pub next_offset: Option<usize>,
    /// The approvals on this page.
    pub routes: Vec<PendingRoute>,
}

/// Everything registering one tool approval needs.
#[derive(Debug, Clone)]
pub struct ToolRegistration<'call> {
    /// What the approval is called, stable across a replay.
    pub stable_request_id: OperationId,
    /// The child that needs it.
    pub child_id: SessionId,
    /// The session at the top of that child's tree.
    pub root_id: SessionId,
    /// The turn that is blocked on it.
    pub work_id: OperationId,
    /// The prepared request the waiter is holding.
    pub request: &'call PermissionRequest,
    /// What answering "always" would hand out.
    pub grants: Vec<SessionGrant>,
    /// The turn to wake once the answer is written down.
    pub worker: Rc<dyn ApprovalWaiter>,
    /// When it was asked.
    pub timestamp_ms: UnixMillis,
}

/// Everything registering one relationship approval needs.
#[derive(Debug, Clone)]
pub struct RelationshipRegistration {
    /// What the approval is called, stable across a replay.
    pub stable_request_id: OperationId,
    /// The child whose parent would change.
    pub child_id: SessionId,
    /// The session at the top of that child's tree.
    pub root_id: SessionId,
    /// What is being proposed.
    pub relationship: RelationshipApproval,
    /// The one line a person is shown.
    pub label: DeliveryContent,
    /// Whether the operation asking had its identity admitted already.
    pub operation_identity_admitted: bool,
    /// When it was asked.
    pub timestamp_ms: UnixMillis,
}

/// The approvals a set of child sessions are still waiting on.
///
/// Every entry point takes `&self`, because concurrent subagent calls on one
/// thread share the registry. The routing state sits behind a [`RefCell`] that
/// is only ever borrowed between awaits: each step re-finds its binding by
/// request id after the durable shell answers, rather than trusting a position
/// taken before it.
#[derive(Debug)]
pub struct Registry<P> {
    persistence: P,
    state: RefCell<RegistryState>,
}

/// The routing half of a [`Registry`].
#[derive(Debug, Default)]
struct RegistryState {
    bindings: Vec<Binding>,
    worker_routes_closed: bool,
    pending_revision: u64,
}

impl RegistryState {
    /// Where the approval under `request_id` sits, when one does.
    fn find_binding(&self, request_id: &OperationId) -> Option<usize> {
        self.bindings
            .iter()
            .position(|binding| &binding.request_id == request_id)
    }

    /// The settled approval under `request_id`, when one is.
    fn find_settled(&self, request_id: &OperationId) -> Option<usize> {
        self.find_binding(request_id)
            .filter(|index| !self.bindings[*index].registration_in_flight)
    }

    /// Moves the generation on, saturating rather than wrapping.
    const fn advance_pending_revision(&mut self) {
        self.pending_revision = self.pending_revision.saturating_add(1);
    }
}

impl<P: ApprovalPersistence> Registry<P> {
    /// An empty registry writing through `persistence`.
    pub fn new(persistence: P) -> Self {
        Self {
            persistence,
            state: RefCell::new(RegistryState::default()),
        }
    }

    /// The durable shell this writes through.
    #[must_use]
    pub const fn persistence(&self) -> &P {
        &self.persistence
    }

    /// The generation the pending list is at.
    ///
    /// It moves whenever an approval joins the list or leaves it, so a reader
    /// that saw one number and then sees another knows its page is stale.
    #[must_use]
    pub fn pending_revision(&self) -> u64 {
        self.state.borrow().pending_revision
    }

    /// A bounded page of the approvals still waiting on somebody.
    #[must_use]
    pub fn pending_routes(&self, offset: usize, limit: usize) -> PendingRouteSnapshot {
        let state = self.state.borrow();
        let settled: Vec<&Binding> = state
            .bindings
            .iter()
            .filter(|binding| !binding.registration_in_flight)
            .collect();
        let total = settled.len();
        let page_offset = pending_route_page_offset(total, offset, limit);
        let count = limit.min(total - page_offset);
        let routes = settled[page_offset..page_offset + count]
            .iter()
            .map(|binding| PendingRoute {
                request_id: binding.request_id.clone(),
                child_id: binding.child_id.clone(),
                tool_arguments_preview: binding.tool_arguments_preview.clone(),
            })
            .collect();
        PendingRouteSnapshot {
            revision: state.pending_revision,
            total,
            offset: page_offset,
            previous_offset: if page_offset == 0 || limit == 0 {
                None
            } else {
                Some(page_offset - page_offset.min(limit))
            },
            next_offset: if limit > 0 && page_offset + count < total {
                Some(page_offset + count)
            } else {
                None
            },
            routes,
        }
    }

    /// Registers the prepared request a waiter is currently blocked on.
    ///
    /// The registry keeps routing identity only; the bounded projection and the
    /// prepared digest belong to the durable shell.
    ///
    /// # Errors
    ///
    /// [`RegistryError::RegistryClosed`] once the waiter routes have been detached,
    /// [`RegistryError::RequestConflict`] when that request id already stands for something
    /// else, and whatever the durable shell refused with.
    pub async fn register_tool(
        &self,
        tracer: &Tracer,
        registration: ToolRegistration<'_>,
    ) -> Result<(), RegistryError> {
        let request = registration.request;
        let prepared_fingerprint = PreparedFingerprint::of_request(request);
        let approval = ApprovalInput {
            id: registration.stable_request_id.clone(),
            child_id: registration.child_id.clone(),
            root_id: registration.root_id,
            subject: ApprovalSubject::Tool {
                work_id: registration.work_id,
                command: bounded(request.command().map(ApprovalProjection::new))?,
                repository_git_programs: bounded(request.repository_git_programs_text().map(ApprovalProjection::new))?,
                file: request.file().cloned(),
                grants: AdmissionGrants::new(registration.grants)
                    .map_err(|_| RegistryError::CommitFailed)?
                    .with_review(registration.worker.grant_review_pending()),
            },
            prepared_fingerprint,
            label: DeliveryContent::new(request.label()).map_err(|_| RegistryError::CommitFailed)?,
            explanation: bounded(request.explanation().map(DeliveryContent::new))?,
            created_at_ms: registration.timestamp_ms,
        };
        self.persist_and_add(
            tracer,
            PersistedApproval {
                input: &approval,
                operation_identity_admitted: false,
            },
            Binding {
                registration: Rc::new(()),
                request_id: registration.stable_request_id,
                child_id: registration.child_id,
                tool_arguments_preview: request.tool_arguments_preview().map(str::to_owned),
                identity_fingerprint: approval.identity_fingerprint(),
                worker: Some(WorkerRoute {
                    waiter: registration.worker,
                    request_id: request.id(),
                }),
                worker_route_detached: false,
                relationship_resolution_in_flight: false,
                registration_in_flight: true,
                response_in_flight: false,
            },
        )
        .await
    }

    /// Registers a proposed change to who a child's parent is.
    ///
    /// # Errors
    ///
    /// [`RegistryError::RequestConflict`] when that request id already stands
    /// for something else, and whatever the durable shell refused with.
    pub async fn register_relationship(
        &self,
        tracer: &Tracer,
        registration: RelationshipRegistration,
    ) -> Result<(), RegistryError> {
        let prepared_fingerprint = PreparedFingerprint::of_relationship(
            registration.relationship.action(),
            registration.child_id.as_str(),
            registration.relationship.prospective_parent_id().as_str(),
            registration.relationship.operation_id().as_str(),
        );
        let approval = ApprovalInput {
            id: registration.stable_request_id.clone(),
            child_id: registration.child_id.clone(),
            root_id: registration.root_id,
            subject: ApprovalSubject::Relationship(registration.relationship),
            prepared_fingerprint,
            label: registration.label,
            explanation: None,
            created_at_ms: registration.timestamp_ms,
        };
        self.persist_and_add(
            tracer,
            PersistedApproval {
                input: &approval,
                operation_identity_admitted: registration.operation_identity_admitted,
            },
            Binding {
                registration: Rc::new(()),
                request_id: registration.stable_request_id,
                child_id: registration.child_id,
                tool_arguments_preview: None,
                identity_fingerprint: approval.identity_fingerprint(),
                worker: None,
                worker_route_detached: false,
                relationship_resolution_in_flight: false,
                registration_in_flight: true,
                response_in_flight: false,
            },
        )
        .await
    }

    /// Takes somebody's answer to one approval.
    ///
    /// The approval is claimed before the answer is written down, so a second
    /// answer arriving while the first is still being written is
    /// [`ResolveResult::Rejected`] rather than a second commit.
    ///
    /// # Errors
    ///
    /// [`RegistryError::RequestNotFound`] when nothing is waiting under that id,
    /// [`RegistryError::WrongChild`] when the answer names another child,
    /// [`RegistryError::StaleRequest`] when the waiter that asked is gone, and
    /// whatever the durable shell refused the answer with.
    pub async fn resolve(
        &self,
        tracer: &Tracer,
        request_id: &OperationId,
        child_id: &SessionId,
        decision: PromptAnswer,
        feedback: Option<String>,
        timestamp_ms: UnixMillis,
    ) -> Result<ResolveResult, RegistryError> {
        let (identity_fingerprint, route) = {
            let mut state = self.state.borrow_mut();
            let Some(index) = state.find_settled(request_id) else {
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "approval rejected request_id={} child_id={} outcome=request_not_found",
                    trace_id(request_id.as_str()),
                    trace_id(child_id.as_str())
                );
                return Err(RegistryError::RequestNotFound);
            };
            let binding = &mut state.bindings[index];
            if &binding.child_id != child_id {
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "approval rejected request_id={} child_id={} outcome=wrong_child",
                    trace_id(request_id.as_str()),
                    trace_id(child_id.as_str())
                );
                return Err(RegistryError::WrongChild);
            }
            if binding.worker_route_detached {
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "approval rejected request_id={} child_id={} outcome=stale_waiter",
                    trace_id(request_id.as_str()),
                    trace_id(child_id.as_str())
                );
                return Err(RegistryError::StaleRequest);
            }
            if decision == PromptAnswer::Always
                && binding
                    .worker
                    .as_ref()
                    .is_some_and(|route| route.waiter.grant_review_pending())
            {
                return Ok(ResolveResult::Rejected);
            }
            if binding.response_in_flight {
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "approval rejected request_id={} child_id={} outcome=response_in_flight",
                    trace_id(request_id.as_str()),
                    trace_id(child_id.as_str())
                );
                return Ok(ResolveResult::Rejected);
            }
            if binding.worker.is_none() && binding.relationship_resolution_in_flight {
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "approval rejected request_id={} child_id={} outcome=relationship_resolution_in_flight",
                    trace_id(request_id.as_str()),
                    trace_id(child_id.as_str())
                );
                return Ok(ResolveResult::Rejected);
            }
            binding.response_in_flight = true;
            (binding.identity_fingerprint, binding.worker.clone())
        };
        let response = ApprovalResponse {
            request_id: request_id.clone(),
            child_id: child_id.clone(),
            decision,
            timestamp_ms,
        };
        let settled = match route {
            Some(route) => {
                let persistence = &self.persistence;
                let commit = || -> Pin<Box<dyn Future<Output = Result<(), PersistenceError>> + '_>> {
                    Box::pin(async {
                        persistence
                            .commit_worker_response(WorkerResponse {
                                response: &response,
                                identity: identity_fingerprint,
                            })
                            .await
                            .inspect_err(|error| {
                                trace_log!(
                                    tracer,
                                    TRACE_SCOPE,
                                    "approval response commit failed request_id={} child_id={} outcome={}",
                                    trace_id(response.request_id.as_str()),
                                    trace_id(response.child_id.as_str()),
                                    error.name()
                                );
                            })
                    })
                };
                let submission = route
                    .waiter
                    .submit_response_after_commit(route.request_id, PromptResponse::new(decision, feedback), &commit)
                    .await;
                match submission {
                    Ok(ResponseSubmission::Accepted) => Settled::Retire,
                    Ok(_) => {
                        trace_log!(
                            tracer,
                            TRACE_SCOPE,
                            "approval rejected request_id={} child_id={} outcome=stale_waiter",
                            trace_id(request_id.as_str()),
                            trace_id(child_id.as_str())
                        );
                        Settled::Rejected
                    }
                    Err(error) => Settled::Failed(error),
                }
            }
            None => match self.persistence.commit_response(&response, identity_fingerprint).await {
                Err(error) => {
                    trace_log!(
                        tracer,
                        TRACE_SCOPE,
                        "approval response commit failed request_id={} child_id={} outcome={}",
                        trace_id(request_id.as_str()),
                        trace_id(child_id.as_str()),
                        error.name()
                    );
                    Settled::Failed(error)
                }
                Ok(()) if decision == PromptAnswer::Once => Settled::RelationshipReady,
                Ok(()) => Settled::Retire,
            },
        };
        let mut state = self.state.borrow_mut();
        let index = state.find_binding(request_id);
        if let Some(index) = index {
            state.bindings[index].response_in_flight = false;
        }
        match settled {
            Settled::Failed(error) => Err(error.into()),
            Settled::Rejected => Ok(ResolveResult::Rejected),
            Settled::RelationshipReady => {
                if let Some(index) = index {
                    state.bindings[index].relationship_resolution_in_flight = true;
                }
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "relationship approval authorized request_id={} child_id={} outcome=ready",
                    trace_id(request_id.as_str()),
                    trace_id(child_id.as_str())
                );
                Ok(ResolveResult::RelationshipReady)
            }
            Settled::Retire => {
                if let Some(index) = index {
                    state.bindings.remove(index);
                    state.advance_pending_revision();
                }
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "approval resolved request_id={} child_id={} outcome={}",
                    trace_id(request_id.as_str()),
                    trace_id(child_id.as_str()),
                    answer_label(decision)
                );
                Ok(ResolveResult::Accepted)
            }
        }
    }

    /// Closes out a relationship change that was approved and then run.
    ///
    /// # Errors
    ///
    /// [`RegistryError::RequestNotFound`] when nothing is waiting under that id,
    /// [`RegistryError::WrongChild`] when it names another child,
    /// [`RegistryError::StaleRequest`] when that approval was never authorized,
    /// and whatever the durable shell refused a terminal failure with.
    pub async fn complete_relationship(
        &self,
        tracer: &Tracer,
        request_id: &OperationId,
        child_id: &SessionId,
        completion: RelationshipCompletion,
        timestamp_ms: UnixMillis,
    ) -> Result<(), RegistryError> {
        {
            let mut state = self.state.borrow_mut();
            let index = state.find_settled(request_id).ok_or(RegistryError::RequestNotFound)?;
            let binding = &mut state.bindings[index];
            if &binding.child_id != child_id {
                return Err(RegistryError::WrongChild);
            }
            if binding.worker.is_some() || !binding.relationship_resolution_in_flight {
                return Err(RegistryError::StaleRequest);
            }
            if completion == RelationshipCompletion::RetryableFailure {
                binding.relationship_resolution_in_flight = false;
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "relationship approval continuation released request_id={} child_id={} outcome=retryable",
                    trace_id(request_id.as_str()),
                    trace_id(child_id.as_str())
                );
                return Ok(());
            }
        }
        if completion == RelationshipCompletion::TerminalFailure
            && let Err(error) = self
                .persistence
                .invalidate(request_id, child_id, Invalidation::Stale, timestamp_ms)
                .await
        {
            let mut state = self.state.borrow_mut();
            if let Some(index) = state.find_binding(request_id) {
                state.bindings[index].relationship_resolution_in_flight = false;
            }
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "relationship approval terminalization failed request_id={} child_id={} outcome={}",
                trace_id(request_id.as_str()),
                trace_id(child_id.as_str()),
                error.name()
            );
            return Err(error.into());
        }
        {
            let mut state = self.state.borrow_mut();
            if let Some(index) = state.find_binding(request_id) {
                state.bindings.remove(index);
                state.advance_pending_revision();
            }
        }
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "relationship approval continuation completed request_id={} child_id={} outcome={}",
            trace_id(request_id.as_str()),
            trace_id(child_id.as_str()),
            completion.label()
        );
        Ok(())
    }

    /// Withdraws one undeliverable tool question without cancelling its child turn.
    ///
    /// The caller must stop accepting answers before withdrawing its own route.
    /// A failed durable retirement leaves a detached, stale binding for recovery.
    /// A concurrent child invalidation can still cancel the waiter until this
    /// withdrawal finishes.
    ///
    /// # Errors
    ///
    /// [`RegistryError::RequestNotFound`] for an unknown request,
    /// [`RegistryError::WrongChild`] for another child's request,
    /// [`RegistryError::StaleRequest`] for a relationship or detached route,
    /// and any refusal from the durable shell.
    pub async fn withdraw_tool_request(
        &self,
        tracer: &Tracer,
        request_id: &OperationId,
        child_id: &SessionId,
        timestamp_ms: UnixMillis,
    ) -> Result<(), RegistryError> {
        let registration = {
            let mut state = self.state.borrow_mut();
            let index = state.find_settled(request_id).ok_or(RegistryError::RequestNotFound)?;
            let binding = &mut state.bindings[index];
            if &binding.child_id != child_id {
                return Err(RegistryError::WrongChild);
            }
            if binding.worker.is_none() || binding.worker_route_detached {
                return Err(RegistryError::StaleRequest);
            }
            binding.worker_route_detached = true;
            Rc::clone(&binding.registration)
        };
        let outcome = self
            .persistence
            .invalidate(request_id, child_id, Invalidation::Cancelled, timestamp_ms)
            .await;
        {
            let mut state = self.state.borrow_mut();
            if let Some(index) = state.find_binding(request_id)
                && &state.bindings[index].child_id == child_id
                && Rc::ptr_eq(&state.bindings[index].registration, &registration)
            {
                if outcome.is_ok() {
                    state.bindings.remove(index);
                    state.advance_pending_revision();
                } else {
                    state.bindings[index].worker.take();
                }
            }
        }
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "approval delivery withdrawn request_id={} child_id={} outcome={}",
            trace_id(request_id.as_str()),
            trace_id(child_id.as_str()),
            if outcome.is_ok() { "retired" } else { "detached" }
        );
        outcome.map_err(Into::into)
    }

    /// Retires every approval one child is waiting on, and denies its waiters.
    ///
    /// An approval whose retirement could not be written down keeps a detached,
    /// stale route so a later invalidation can try again; its waiter is denied
    /// either way, so nothing is left blocked on an answer that is not coming.
    ///
    /// Answers how many approvals were retired.
    ///
    /// # Errors
    ///
    /// The first refusal the durable shell gave, after every approval has been
    /// attempted.
    pub async fn invalidate_child(
        &self,
        tracer: &Tracer,
        child_id: &SessionId,
        invalidation: Invalidation,
        timestamp_ms: UnixMillis,
    ) -> Result<usize, RegistryError> {
        let request_ids: Vec<OperationId> = self
            .state
            .borrow()
            .bindings
            .iter()
            .rev()
            .filter(|binding| &binding.child_id == child_id && !binding.registration_in_flight)
            .map(|binding| binding.request_id.clone())
            .collect();
        let mut first_error: Option<PersistenceError> = None;
        let mut changed = 0;
        for request_id in request_ids {
            let outcome = self
                .persistence
                .invalidate(&request_id, child_id, invalidation, timestamp_ms)
                .await;
            let route = {
                let mut state = self.state.borrow_mut();
                let Some(index) = state.find_binding(&request_id) else {
                    continue;
                };
                if let Err(error) = outcome {
                    trace_log!(
                        tracer,
                        TRACE_SCOPE,
                        "approval invalidation failed request_id={} child_id={} outcome={}",
                        trace_id(request_id.as_str()),
                        trace_id(child_id.as_str()),
                        error.name()
                    );
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                    trace_log!(
                        tracer,
                        TRACE_SCOPE,
                        "approval worker detached request_id={} child_id={} reason=persistence_failed",
                        trace_id(request_id.as_str()),
                        trace_id(child_id.as_str())
                    );
                    let binding = &mut state.bindings[index];
                    binding.worker_route_detached = true;
                    binding.worker.take()
                } else {
                    trace_log!(
                        tracer,
                        TRACE_SCOPE,
                        "approval invalidated request_id={} child_id={} outcome={}",
                        trace_id(request_id.as_str()),
                        trace_id(child_id.as_str()),
                        invalidation.status().status().label()
                    );
                    let route = state.bindings.remove(index).worker;
                    state.advance_pending_revision();
                    changed += 1;
                    route
                }
            };
            if let Some(route) = route {
                route.waiter.cancel_approval_turn();
            }
        }
        match first_error {
            Some(error) => Err(error.into()),
            None => Ok(changed),
        }
    }

    /// Retires every waiter route before the turns holding them can exit.
    ///
    /// The durable approvals behind them are reconciled by host-exit recovery,
    /// so nothing here writes anything down. A waiter route offered afterwards
    /// is refused with [`RegistryError::RegistryClosed`].
    pub fn detach_worker_routes(&self, tracer: &Tracer) {
        let mut state = self.state.borrow_mut();
        state.worker_routes_closed = true;
        let mut index = state.bindings.len();
        while index > 0 {
            index -= 1;
            if state.bindings[index].worker.is_none() {
                continue;
            }
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "approval route retired request_id={} child_id={} reason=owner_shutdown",
                trace_id(state.bindings[index].request_id.as_str()),
                trace_id(state.bindings[index].child_id.as_str())
            );
            state.bindings.remove(index);
            state.advance_pending_revision();
        }
    }

    /// Writes one approval down and, if that worked, starts routing it.
    ///
    /// A registration that repeats one already held is a replay and changes
    /// nothing; one that reuses a request id for anything else is a conflict.
    /// The binding is reserved before the write so a concurrent registration
    /// under the same id is judged against it, but nothing can answer or list
    /// it until the durable shell has confirmed it.
    async fn persist_and_add(
        &self,
        tracer: &Tracer,
        approval: PersistedApproval<'_>,
        binding: Binding,
    ) -> Result<(), RegistryError> {
        let request_id = binding.request_id.clone();
        let child_id = binding.child_id.clone();
        {
            let mut state = self.state.borrow_mut();
            if binding.worker.is_some() && state.worker_routes_closed {
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "approval registration failed request_id={} child_id={} outcome=worker_routes_closed",
                    trace_id(request_id.as_str()),
                    trace_id(child_id.as_str())
                );
                return Err(RegistryError::RegistryClosed);
            }
            if let Some(index) = state.find_binding(&request_id) {
                let existing = &state.bindings[index];
                if existing.child_id != binding.child_id
                    || existing.identity_fingerprint != binding.identity_fingerprint
                    || !WorkerRoute::same(existing.worker.as_ref(), binding.worker.as_ref())
                {
                    trace_log!(
                        tracer,
                        TRACE_SCOPE,
                        "approval rejected request_id={} child_id={} outcome=request_conflict",
                        trace_id(request_id.as_str()),
                        trace_id(child_id.as_str())
                    );
                    return Err(RegistryError::RequestConflict);
                }
                return Ok(());
            }
            state.bindings.push(binding);
        }
        let registered = self.persistence.register(approval).await;
        let mut state = self.state.borrow_mut();
        let index = state.find_binding(&request_id);
        if let Err(error) = registered {
            if let Some(index) = index {
                state.bindings.remove(index);
            }
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "approval registration failed request_id={} child_id={} outcome={}",
                trace_id(request_id.as_str()),
                trace_id(child_id.as_str()),
                error.name()
            );
            return Err(error.into());
        }
        let Some(index) = index else {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "approval registration failed request_id={} child_id={} outcome=worker_routes_closed",
                trace_id(request_id.as_str()),
                trace_id(child_id.as_str())
            );
            return Err(RegistryError::RegistryClosed);
        };
        state.bindings[index].registration_in_flight = false;
        state.advance_pending_revision();
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "approval registered request_id={} child_id={} outcome=pending",
            trace_id(approval.input.id.as_str()),
            trace_id(approval.input.child_id.as_str())
        );
        Ok(())
    }
}

/// How the durable half of answering one approval came out.
enum Settled {
    /// The approval is finished with.
    Retire,
    /// The waiter had moved on, so nothing changed.
    Rejected,
    /// The relationship change may now run.
    RelationshipReady,
    /// The answer could not be written down.
    Failed(PersistenceError),
}

/// Where the page holding `requested` starts, clamped to the last page.
fn pending_route_page_offset(total: usize, requested: usize, limit: usize) -> usize {
    if total == 0 || limit == 0 {
        return 0;
    }
    let last_page = ((total - 1) / limit) * limit;
    (requested - (requested % limit)).min(last_page)
}

/// How much of an identifier a trace line quotes.
///
/// Only the trace line is affected, and only for an identifier both longer than 64 bytes and
/// not ASCII.
pub fn trace_id(value: &str) -> &str {
    trogonai_harness_text::boundary::prefix_by_bytes(value, TRACE_ID_BYTES)
}

/// The spelling an answer is recorded under.
pub(crate) const fn answer_label(answer: PromptAnswer) -> &'static str {
    match answer {
        PromptAnswer::Once => "once",
        PromptAnswer::Always => "always",
        PromptAnswer::Deny => "deny",
    }
}

/// Text this boundary will not carry is a durable refusal, not a panic.
fn bounded<T, E>(text: Option<Result<T, E>>) -> Result<Option<T>, RegistryError> {
    text.transpose().map_err(|_| RegistryError::CommitFailed)
}

#[cfg(test)]
mod tests;
