//! Turning a permission question into what a person is shown.

use std::cell::RefCell;
use std::fmt;

use async_trait::async_trait;
use trogonai_harness_permissions::{PermissionRequest, PromptFailed, PromptResponse, Prompter, SessionGrant};
use trogonai_harness_subagent::approval_registry::RegistryError;
use trogonai_harness_subagent::communication::{PreparedFingerprint, stable_approval_id};
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_text::FileReview;
use trogonai_harness_types::ToolCall;
use trogonai_harness_types::time::UnixMillis;

use crate::worker_runtime::{PermissionAskRefusedError, PermissionObserver};

use super::TurnContext;
use super::permission::RegisterApprovalError;

impl<'session> TurnContext<'session> {
    /// A prompter that asks through this turn's own worker.
    #[must_use]
    pub fn permission_prompter(&mut self) -> TurnPrompter<'_, 'session> {
        TurnPrompter::new(self)
    }
}

/// Asks a person through the [`WorkerRuntime`](crate::worker_runtime::WorkerRuntime)
/// this turn is carried by, registering the question as a pending approval the
/// moment the worker takes it.
///
/// Holds `turn` behind a [`RefCell`] rather than the plain `&mut TurnContext`
/// `TurnPrompter::new` is given, for the reason
/// [`Context`](crate::subagent_adapter::context::Context) already does: the
/// worker's own call reaches back into the same turn through
/// `PermissionObservation::observe` before this call returns, and a
/// `&self`-receiver trait method has nothing else to hand that inner call.
pub struct TurnPrompter<'turn, 'session> {
    turn: RefCell<&'turn mut TurnContext<'session>>,
}

impl<'turn, 'session> TurnPrompter<'turn, 'session> {
    fn new(turn: &'turn mut TurnContext<'session>) -> Self {
        Self {
            turn: RefCell::new(turn),
        }
    }
}

impl fmt::Debug for TurnPrompter<'_, '_> {
    /// Names the prompter and nothing it is holding.
    ///
    /// A turn mid-question is exactly the state a debug print would otherwise
    /// tempt somebody into borrowing again to describe.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TurnPrompter")
    }
}

#[async_trait(?Send)]
impl Prompter for TurnPrompter<'_, '_> {
    /// Asks the child's worker, registering the question as a pending
    /// approval before it is shown to anybody.
    ///
    /// `review` is accepted and ignored. [`Prompter::request`]'s own doc says a transport that
    /// cannot draw a diff still returns a valid answer, and this one cannot: the worker's
    /// pending question carries no review, only
    /// [`WorkerRuntime::snapshot_state`](crate::worker_runtime::WorkerRuntime::snapshot_state)'s
    /// read-side view does, and nothing before this call ever wrote one there for a question to
    /// have.
    #[expect(
        clippy::await_holding_refcell_ref,
        reason = "`WorkerRuntime::worker_runtime`'s own doc accepts a borrow held across an await on this exact cell: a lock would deadlock in silence and a `RefCell` panics and names the line instead, which is why it is a `RefCell`. Nothing reachable from this await can reenter it: `PermissionObservation::observe` never borrows `worker`, only clones the `Rc` handle for `TurnWaiter`, whose own borrows happen later, on the unrelated call an answer arrives through"
    )]
    async fn request(
        &self,
        request: PermissionRequest,
        call: &ToolCall,
        review: Option<&FileReview<'_>>,
        grant_offer: &[SessionGrant],
    ) -> Result<PromptResponse, PromptFailed> {
        let _ = review;

        let (worker, tracer, child_id, work_id) = {
            let turn = self.turn.borrow();
            let child_id = turn
                .child_id()
                .cloned()
                .ok_or_else(|| PromptFailed::Broken("this turn is not attached to a child".into()))?;
            let work_id = turn
                .active_work_id()
                .cloned()
                .ok_or_else(|| PromptFailed::Broken("this turn is running no queued work".into()))?;
            (
                std::rc::Rc::clone(turn.worker_runtime()),
                std::sync::Arc::clone(turn.tracer()),
                child_id,
                work_id,
            )
        };

        let prepared = PreparedFingerprint::of_request(&request);
        let stable_id = stable_approval_id(child_id.as_str(), work_id.as_str(), prepared);
        let grants = default_or_offered_grants(call, &request, grant_offer);

        let observation = PermissionObservation {
            turn: &self.turn,
            stable_id,
            grants,
        };

        let asked = worker
            .borrow_mut()
            .ask_permission_observed(request, Some(&observation), tracer.as_ref())
            .await
            .map_err(map_ask_refused)?;
        Ok(asked.answer().await)
    }
}

/// The grants a question is offered under: `grant_offer`, or one built from
/// `call` and `request` when none were given.
fn default_or_offered_grants(
    call: &ToolCall,
    request: &PermissionRequest,
    grant_offer: &[SessionGrant],
) -> Vec<SessionGrant> {
    if grant_offer.is_empty() {
        vec![SessionGrant::new(
            call.name.as_str(),
            request.command().unwrap_or(call.name.as_str()),
        )]
    } else {
        grant_offer.to_vec()
    }
}

/// The turn a registered approval would wake, and what to register for it.
struct PermissionObservation<'obs, 'turn, 'session> {
    turn: &'obs RefCell<&'turn mut TurnContext<'session>>,
    stable_id: OperationId,
    grants: Vec<SessionGrant>,
}

#[async_trait(?Send)]
impl PermissionObserver for PermissionObservation<'_, '_, '_> {
    /// Registers `request` as an approval this turn's queued work is now
    /// waiting on.
    #[expect(
        clippy::await_holding_refcell_ref,
        reason = "`TurnContext::register_approval` is an `async fn(&mut self)`, so the guard necessarily spans it. Nothing else on this call graph can present a second borrow of this cell while it is held: `TurnPrompter::request` builds this observation and does not touch `self.turn` again until the future it is passed into resolves, and `register_approval`'s own body (approval registry writes, work-state transitions, the session log) never reaches back into a `Prompter` or `PermissionObserver`"
    )]
    async fn observe(&self, request: &PermissionRequest) -> Result<(), PermissionAskRefusedError> {
        let mut turn = self.turn.borrow_mut();
        let timestamp_ms = UnixMillis::from_system_time(turn.session.host.clock.now())
            .ok_or(PermissionAskRefusedError::RegistrationFailed)?;
        turn.register_approval(self.stable_id.clone(), request, self.grants.clone(), timestamp_ms)
            .await
            .map_err(map_register_approval_error)
    }
}

/// Narrows a refused registration onto the two causes an observer may report.
///
/// Every arm besides the capacity one is already refused earlier, at the child-id and work-id
/// checks in [`Prompter::request`], since this turn's identity cannot change between that check
/// and this call; they are kept here rather than made unreachable because
/// [`RegisterApprovalError`] is a public enum this function cannot assume stays that shape.
fn map_register_approval_error(error: RegisterApprovalError) -> PermissionAskRefusedError {
    match error {
        RegisterApprovalError::NotRegistered(RegistryError::CapacityExceeded) => {
            PermissionAskRefusedError::CapacityExceeded
        }
        RegisterApprovalError::RegistryClosed
        | RegisterApprovalError::ChildNotAttached
        | RegisterApprovalError::StaleRequest
        | RegisterApprovalError::AuthorityUnreadable(_)
        | RegisterApprovalError::WorkNotHeld(_)
        | RegisterApprovalError::NotRegistered(_) => PermissionAskRefusedError::RegistrationFailed,
    }
}

/// Narrows a refused ask onto the two failures [`PromptFailed`] can carry.
fn map_ask_refused(refused: PermissionAskRefusedError) -> PromptFailed {
    match refused {
        PermissionAskRefusedError::RequestIdExhausted => {
            PromptFailed::Broken("no request number is left to ask under".into())
        }
        PermissionAskRefusedError::RegistrationFailed => {
            PromptFailed::Broken("the question could not be registered".into())
        }
        PermissionAskRefusedError::CapacityExceeded => {
            PromptFailed::Broken("no room is left to register the question".into())
        }
    }
}

#[cfg(test)]
mod tests;
