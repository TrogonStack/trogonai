//! Durable child permission forwarding to the surface that owns the parent.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use async_trait::async_trait;
use trogonai_harness_host::CancelToken;
use trogonai_harness_permissions::{
    PermissionRequest, PromptAnswer, PromptFailed, PromptResponse, Prompter, SessionGrant,
};
use trogonai_harness_subagent::approval_registry::{
    ApprovalCommit, ApprovalWaiter, PersistenceError, ResolveResult, ResponseSubmission, ToolRegistration,
};
use trogonai_harness_subagent::communication::{Invalidation, PreparedFingerprint, stable_approval_id};
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_subagent::work_events::{ApprovalTransition, await_approval, resume_approval};
use trogonai_harness_text::FileReview;
use trogonai_harness_types::{SessionId, ToolCall, UnixMillis, WorkId};

use super::runtime::Runtime;
use crate::subagent_execution::turn_context::permission::ApprovalWorkMove;

/// Per-call dispatch state supplied after the child's permission ladder admits it.
pub trait AdmittedChildDispatch {
    /// Dispatcher retaining the surface's policy and worker fences.
    fn dispatcher(&self) -> &trogonai_harness_tooling::dispatch::Dispatcher;
    /// Context bound to the actual admitted call.
    fn context(&self) -> &trogonai_harness_contracts::tool::ToolContext;
}

/// Rebuilds a surface's dispatch state for one admitted child call.
pub trait ChildDispatchFactory {
    /// Host restrictions that apply to the child before dispatch.
    fn approval_policy(&self) -> Option<&dyn trogonai_harness_permissions::approval_policy::ApprovalDecisionPolicy> {
        None
    }

    /// Carries the exact admission through the surface's final dispatch gate.
    fn for_call(&self, request: &crate::tool_contracts::ToolExecutionRequest<'_>) -> Box<dyn AdmittedChildDispatch>;
}

/// A child's question, registered durably before its parent's surface sees it.
pub struct ForwardingPrompter<'a, 'runtime> {
    runtime: &'a Runtime<'runtime>,
    parent: &'a dyn Prompter,
    child: SessionId,
    work: WorkId,
    cancel: &'a CancelToken,
}

impl<'runtime> Runtime<'runtime> {
    /// Binds permission forwarding to a running child's host-owned identity.
    pub fn permission_prompter<'a>(
        &'a self,
        parent: &'a dyn Prompter,
        child: SessionId,
        work: WorkId,
        cancel: &'a CancelToken,
    ) -> ForwardingPrompter<'a, 'runtime> {
        ForwardingPrompter {
            runtime: self,
            parent,
            child,
            work,
            cancel,
        }
    }
}

#[derive(Debug)]
struct ForwardedAnswer {
    request_id: u64,
    grant_review_pending: Cell<bool>,
    response: RefCell<Option<PromptResponse>>,
    cancelled: Cell<bool>,
    cancel: CancelToken,
}

#[async_trait(?Send)]
impl ApprovalWaiter for ForwardedAnswer {
    fn grant_review_pending(&self) -> bool {
        self.grant_review_pending.get()
    }

    async fn submit_response_after_commit(
        &self,
        request_id: u64,
        response: PromptResponse,
        commit: ApprovalCommit<'_>,
    ) -> Result<ResponseSubmission, PersistenceError> {
        if self.cancelled.get() || self.cancel.is_cancelled() || self.response.borrow().is_some() {
            return Ok(ResponseSubmission::NoPending);
        }
        if request_id != self.request_id {
            return Ok(ResponseSubmission::Stale);
        }
        commit().await?;
        if self.cancelled.get() || self.cancel.is_cancelled() {
            return Ok(ResponseSubmission::NoPending);
        }
        *self.response.borrow_mut() = Some(response);
        Ok(ResponseSubmission::Accepted)
    }

    fn cancel_approval_turn(&self) {
        self.cancelled.set(true);
        self.cancel.cancel();
    }
}

impl ForwardingPrompter<'_, '_> {
    async fn transition_work(
        &self,
        work: &OperationId,
        target: ApprovalWorkMove,
        timestamp: UnixMillis,
    ) -> Result<(), PromptFailed> {
        let mut transaction = self
            .runtime
            .scheduler
            .lock(self.runtime.host, &self.child)
            .await
            .map_err(Self::broken)?;
        let mut record = transaction.control().load().await.map_err(Self::broken)?;
        let moved = match target {
            ApprovalWorkMove::ToAwaitingApproval => await_approval(&mut record, work, timestamp),
            ApprovalWorkMove::ToRunning => {
                let ledger = transaction.ledger().load().await.map_err(Self::broken)?;
                if ledger
                    .approvals()
                    .iter()
                    .any(|approval| approval.resolution.is_pending() && approval.subject.work_id() == Some(work))
                {
                    return Ok(());
                }
                resume_approval(&mut record, work, timestamp)
            }
        }
        .map_err(Self::broken)?;
        if self.cancel.is_cancelled() {
            return Err(PromptFailed::Unavailable);
        }
        match moved {
            ApprovalTransition::Changed => transaction.control().save(&record).await.map_err(Self::broken),
            ApprovalTransition::AlreadyInState => Ok(()),
            ApprovalTransition::CancellationWon | ApprovalTransition::StaleWork => Err(PromptFailed::Unavailable),
        }
    }

    fn now(&self) -> Result<UnixMillis, PromptFailed> {
        UnixMillis::from_system_time(self.runtime.host.clock.now())
            .ok_or_else(|| PromptFailed::Broken("the permission clock is unavailable".into()))
    }

    fn broken(error: impl std::fmt::Display) -> PromptFailed {
        PromptFailed::Broken(error.to_string())
    }
}

#[async_trait(?Send)]
impl Prompter for ForwardingPrompter<'_, '_> {
    async fn request(
        &self,
        request: PermissionRequest,
        call: &ToolCall,
        review: Option<&FileReview<'_>>,
        grant_offer: &[SessionGrant],
    ) -> Result<PromptResponse, PromptFailed> {
        self.forward(request, call, review, grant_offer, None).await
    }

    async fn request_with_grant_check(
        &self,
        request: PermissionRequest,
        call: &ToolCall,
        review: Option<&FileReview<'_>>,
        grant_offer: &[SessionGrant],
        requires_escalation: &dyn Fn() -> bool,
    ) -> Result<PromptResponse, PromptFailed> {
        self.forward(request, call, review, grant_offer, Some(requires_escalation))
            .await
    }
}

impl ForwardingPrompter<'_, '_> {
    async fn forward(
        &self,
        request: PermissionRequest,
        call: &ToolCall,
        review: Option<&FileReview<'_>>,
        grant_offer: &[SessionGrant],
        requires_escalation: Option<&dyn Fn() -> bool>,
    ) -> Result<PromptResponse, PromptFailed> {
        if self.cancel.is_cancelled() {
            return Err(PromptFailed::Unavailable);
        }
        let snapshot = self
            .runtime
            .authority_resolver
            .resolve(&self.child)
            .await
            .map_err(Self::broken)?;
        if snapshot.root_id() != &self.runtime.root_id {
            return Err(PromptFailed::Unavailable);
        }
        let work = OperationId::new(self.work.as_str()).map_err(Self::broken)?;
        let timestamp = self.now()?;
        // A managed slot owns execution while its compatibility control queue
        // still names Pending work. Admit that exact work before registering.
        if self.runtime.managed.has_running_child(&self.child) {
            let mut held = self
                .runtime
                .scheduler
                .lock(self.runtime.host, &self.child)
                .await
                .map_err(Self::broken)?;
            let mut record = held.control().load().await.map_err(Self::broken)?;
            let index = record
                .queue
                .iter()
                .position(|queued| queued.id == work)
                .ok_or(PromptFailed::Unavailable)?;
            if record.queue[index].status == trogonai_harness_subagent::QueueStatus::Pending {
                trogonai_harness_subagent::execution::work::admit_work(&mut record, index, timestamp)
                    .map_err(Self::broken)?;
                held.control().save(&record).await.map_err(Self::broken)?;
            }
        }
        let registry = if self.runtime.managed.has_running_child(&self.child) {
            self.runtime.managed.approvals()
        } else {
            &self.runtime.approvals
        };
        let stable_id = stable_approval_id(
            self.child.as_str(),
            self.work.as_str(),
            PreparedFingerprint::of_request(&request),
        );
        {
            let mut held = self
                .runtime
                .scheduler
                .lock(self.runtime.host, &self.child)
                .await
                .map_err(Self::broken)?;
            if held
                .ledger()
                .load_optional()
                .await
                .map_err(Self::broken)?
                .is_some_and(|ledger| ledger.approvals().iter().any(|approval| approval.id == stable_id))
            {
                return Err(PromptFailed::Unavailable);
            }
        }
        let waiter = Rc::new(ForwardedAnswer {
            request_id: request.id(),
            grant_review_pending: Cell::new(requires_escalation.is_some()),
            response: RefCell::new(None),
            cancelled: Cell::new(false),
            cancel: self.cancel.clone(),
        });
        let grants = if grant_offer.is_empty() {
            vec![SessionGrant::new(
                call.name.as_str(),
                request.command().unwrap_or(call.name.as_str()),
            )]
        } else {
            grant_offer.to_vec()
        };
        registry
            .register_tool(
                self.runtime.host.tracer,
                ToolRegistration {
                    stable_request_id: stable_id.clone(),
                    child_id: self.child.clone(),
                    root_id: snapshot.root_id().clone(),
                    work_id: work.clone(),
                    request: &request,
                    grants,
                    worker: waiter.clone(),
                    timestamp_ms: timestamp,
                },
            )
            .await
            .map_err(Self::broken)?;
        let mut withdraw = false;
        let forwarded = async {
            self.transition_work(&work, ApprovalWorkMove::ToAwaitingApproval, timestamp)
                .await?;
            let asking = self.parent.request(request, call, review, grant_offer);
            futures_util::pin_mut!(asking);
            let cancelled = self.cancel.cancelled();
            futures_util::pin_mut!(cancelled);
            let response = match futures_util::future::select(asking, cancelled).await {
                futures_util::future::Either::Left((Ok(response), _)) => response,
                futures_util::future::Either::Left((Err(PromptFailed::Unavailable), _)) => {
                    withdraw = true;
                    return Err(PromptFailed::Unavailable);
                }
                other => {
                    let _ = registry
                        .invalidate_child(
                            self.runtime.host.tracer,
                            &self.child,
                            Invalidation::Cancelled,
                            self.now()?,
                        )
                        .await;
                    return match other {
                        futures_util::future::Either::Left((Err(error), _)) => Err(error),
                        _ => Err(PromptFailed::Unavailable),
                    };
                }
            };
            // Resolving Always would publish the root grant before the fresh answer.
            if response.answer() == PromptAnswer::Always {
                if requires_escalation.is_some_and(|check| check()) {
                    withdraw = true;
                    return Ok(response);
                }
                waiter.grant_review_pending.set(false);
            }
            let resolved = registry
                .resolve(
                    self.runtime.host.tracer,
                    &stable_id,
                    &self.child,
                    response.answer(),
                    response.feedback().map(str::to_owned),
                    self.now()?,
                )
                .await
                .map_err(Self::broken)?;
            if resolved != ResolveResult::Accepted || self.cancel.is_cancelled() {
                return Err(PromptFailed::Unavailable);
            }
            let answer = waiter.response.borrow_mut().take();
            answer.ok_or(PromptFailed::Unavailable)
        }
        .await;
        if withdraw && !self.cancel.is_cancelled() {
            waiter.cancelled.set(true);
            registry
                .withdraw_tool_request(self.runtime.host.tracer, &stable_id, &self.child, self.now()?)
                .await
                .map_err(Self::broken)?;
            self.transition_work(&work, ApprovalWorkMove::ToRunning, self.now()?)
                .await?;
        } else if withdraw || forwarded.is_err() {
            let _ = registry
                .invalidate_child(
                    self.runtime.host.tracer,
                    &self.child,
                    Invalidation::Cancelled,
                    self.now()?,
                )
                .await;
        }
        if self.cancel.is_cancelled() && forwarded.is_ok() {
            return Err(PromptFailed::Unavailable);
        }
        forwarded
    }
}

/// Adds the parent's approval surface to a child's ordinary permission ladder.
pub struct ChildCallPermission<'a> {
    /// The policy and live authority that settle the call first.
    pub inner: &'a crate::permission_ladder::TurnCallPermission<'a>,
    /// The same target judgement used by that policy.
    pub judgement: &'a trogonai_harness_tooling::CallJudgement<'a>,
    /// The authorized parent surface, when this runner can reach one.
    pub prompter: Option<&'a dyn Prompter>,
    /// Per-turn question numbering, independent of model-written call ids.
    pub next_request: Cell<u64>,
}

#[async_trait(?Send)]
impl crate::step_run::CallPermission for ChildCallPermission<'_> {
    async fn decide<'grant>(
        &'grant self,
        call: &ToolCall,
        change: &'grant crate::step_run::CallChange,
        authority: Option<&crate::runtime_deps::ResolvedLiveToolAuthority>,
        revalidation: Option<&crate::tool_contracts::LivePermissionRevalidation<'grant>>,
        review: Option<trogonai_harness_permissions::classification::ReviewTurnContext<'_>>,
    ) -> Result<
        trogonai_harness_tooling::command_admission::PermissionOutcome<'grant>,
        crate::tool_admission::PermissionRequestFailedError,
    > {
        let prompt = change.prepared().and_then(|_| self.file_prompt());
        let settled = self
            .inner
            .decide_asking(call, change, authority, revalidation, review, prompt)
            .await?;
        if change.prepared().is_some() {
            return Ok(settled);
        }
        self.ask(settled, self.judgement, call).await
    }

    async fn decide_nested<'grant>(
        &'grant self,
        call: &ToolCall,
        change: &'grant crate::step_run::CallChange,
        existence: &dyn trogonai_harness_tooling::call_target::DynamicToolCatalog,
        authority: Option<&crate::runtime_deps::ResolvedLiveToolAuthority>,
    ) -> Result<
        trogonai_harness_tooling::command_admission::PermissionOutcome<'grant>,
        crate::tool_admission::PermissionRequestFailedError,
    > {
        let prompt = change.prepared().and_then(|_| self.file_prompt());
        let settled = self
            .inner
            .decide_nested_asking(call, change, existence, authority, prompt)
            .await?;
        if change.prepared().is_some() {
            return Ok(settled);
        }
        self.ask(settled, &self.judgement.judging_by(existence), call).await
    }
}

impl ChildCallPermission<'_> {
    fn request_id(&self) -> u64 {
        let id = self.next_request.get();
        self.next_request.set(id.saturating_add(1));
        id
    }

    fn file_prompt(&self) -> Option<(&dyn Prompter, u64)> {
        self.prompter.map(|prompter| (prompter, self.request_id()))
    }

    /// Puts a refusal a person could answer to the parent's surface, and
    /// returns what they said.
    async fn ask<'grant>(
        &self,
        settled: trogonai_harness_tooling::command_admission::PermissionOutcome<'grant>,
        judgement: &trogonai_harness_tooling::CallJudgement<'_>,
        call: &ToolCall,
    ) -> Result<
        trogonai_harness_tooling::command_admission::PermissionOutcome<'grant>,
        crate::tool_admission::PermissionRequestFailedError,
    > {
        let arguments = serde_json::from_str(&call.arguments_json).unwrap_or(serde_json::Value::Null);
        let id = self.request_id();
        trogonai_harness_tooling::permission_prompt::permission_outcome_asking(
            settled,
            judgement,
            self.prompter,
            call,
            &arguments,
            id,
            None,
        )
        .await
        .map_err(|error| crate::tool_admission::PermissionRequestFailedError::Unavailable(error.to_string()))
    }
}

#[cfg(test)]
mod tests;
