//! The shared [`SubagentProvider`] registered for ACP parent turns.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::future::LocalBoxFuture;
use trogonai_harness_host::HttpTransport;
use trogonai_harness_subagent::command::Command;
use trogonai_harness_subagent::{Outcome, SubagentProvider};
use trogonai_harness_types::{SubagentStatus, ToolCall, ToolCallId, ToolLifecycleId};

use crate::prompt::context::AcpContext;
use crate::prompt::subagent_host::SubagentHostBundle;
use crate::prompt::subagent_progress_sink::SubagentInvocationSlot;

/// The active turn and the host it installed, behind a transport-erased face
/// so one provider can serve whichever transport the session runs on.
trait BoundTurn {
    fn execute<'call>(
        &'call self,
        invocations: &'call SubagentInvocationSlot,
        command: &'call Command,
        invocation_id: &'call ToolCallId,
        trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> LocalBoxFuture<'call, (Outcome, Option<SubagentStatus>)>;

    fn execute_request<'call>(
        &'call self,
        invocations: &'call SubagentInvocationSlot,
        request: &'call trogonai_harness_subagent::model_contract::ModelRequest,
        invocation_id: &'call ToolCallId,
        trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> LocalBoxFuture<'call, (Outcome, Option<SubagentStatus>)>;
}

struct TurnBinding<T: HttpTransport + Clone + 'static> {
    turn: Rc<RefCell<AcpContext<T>>>,
    host: Rc<SubagentHostBundle<T>>,
}

impl<T: HttpTransport + Clone + 'static> BoundTurn for TurnBinding<T> {
    fn execute<'call>(
        &'call self,
        invocations: &'call SubagentInvocationSlot,
        command: &'call Command,
        invocation_id: &'call ToolCallId,
        trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> LocalBoxFuture<'call, (Outcome, Option<SubagentStatus>)> {
        Box::pin(async move {
            let progress = invocations.progress_sink(&self.turn, invocation_id);
            let ctx = self.turn.borrow().detached().with_delegating_span(trace_parent);
            self.host
                .execute(ctx, command, invocation_id, progress.as_deref())
                .await
        })
    }

    fn execute_request<'call>(
        &'call self,
        invocations: &'call SubagentInvocationSlot,
        request: &'call trogonai_harness_subagent::model_contract::ModelRequest,
        invocation_id: &'call ToolCallId,
        trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> LocalBoxFuture<'call, (Outcome, Option<SubagentStatus>)> {
        Box::pin(async move {
            let progress = invocations.progress_sink(&self.turn, invocation_id);
            let ctx = self.turn.borrow().detached().with_delegating_span(trace_parent);
            self.host
                .execute_managed_request(ctx, request, invocation_id, progress.as_deref())
                .await
        })
    }
}

/// Executes subagent commands against whichever host the active turn installed.
pub struct AcpSubagentProvider {
    turn: RefCell<Option<Rc<dyn BoundTurn>>>,
    invocations: SubagentInvocationSlot,
}

impl AcpSubagentProvider {
    /// A provider that refuses every call until a turn binds a host.
    #[must_use]
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "registered as `Arc<dyn SubagentProvider>`; not being `Send` keeps it on the dispatch thread"
    )]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            turn: RefCell::new(None),
            invocations: SubagentInvocationSlot::new(),
        })
    }

    /// Binds the active turn and its host for the duration of one prompt.
    pub(crate) fn bind_turn<T: HttpTransport + Clone + 'static>(
        self: &Arc<Self>,
        turn: &Rc<RefCell<AcpContext<T>>>,
        host: &Rc<SubagentHostBundle<T>>,
    ) {
        self.bind(turn, host);
    }

    /// Binds the turn and hands back the binding it now holds.
    fn bind<T: HttpTransport + Clone + 'static>(
        &self,
        turn: &Rc<RefCell<AcpContext<T>>>,
        host: &Rc<SubagentHostBundle<T>>,
    ) -> Rc<dyn BoundTurn> {
        let binding: Rc<dyn BoundTurn> = Rc::new(TurnBinding {
            turn: Rc::clone(turn),
            host: Rc::clone(host),
        });
        *self.turn.borrow_mut() = Some(Rc::clone(&binding));
        binding
    }

    pub(crate) fn enter_turn<T: HttpTransport + Clone + 'static>(
        self: &Arc<Self>,
        turn: &Rc<RefCell<AcpContext<T>>>,
        host: &Rc<SubagentHostBundle<T>>,
    ) -> SubagentTurn {
        let binding = self.bind(turn, host);
        SubagentTurn {
            provider: Arc::clone(self),
            binding,
        }
    }

    pub(crate) fn has_bound_turn(&self) -> bool {
        self.turn.borrow().is_some()
    }

    /// Clears the turn binding so a finished turn cannot answer later calls.
    pub fn clear_turn(self: &Arc<Self>) {
        self.turn.borrow_mut().take();
        self.invocations.clear_all();
    }

    /// Binds one subagent tool call before dispatch runs it.
    pub fn bind_invocation(self: &Arc<Self>, call: &ToolCall, lifecycle_id: ToolLifecycleId) {
        self.invocations.bind(call, lifecycle_id);
    }

    /// Binds one subagent tool call for as long as the returned claim lives,
    /// so a call abandoned mid-flight leaves no row behind.
    pub fn enter_invocation(self: &Arc<Self>, call: &ToolCall, lifecycle_id: ToolLifecycleId) -> SubagentInvocation {
        self.bind_invocation(call, lifecycle_id);
        SubagentInvocation {
            provider: Arc::clone(self),
            call_id: call.id.clone(),
        }
    }

    /// Clears the per-call binding after dispatch finishes.
    pub fn clear_invocation(self: &Arc<Self>, call_id: &ToolCallId) {
        self.invocations.clear(call_id);
    }

    /// The completion status captured while the call ran, if any.
    pub fn take_completion(self: &Arc<Self>, call_id: &ToolCallId) -> Option<SubagentStatus> {
        self.invocations.take_completion(call_id)
    }
}

#[must_use]
pub(crate) struct SubagentTurn {
    provider: Arc<AcpSubagentProvider>,
    binding: Rc<dyn BoundTurn>,
}

impl Drop for SubagentTurn {
    fn drop(&mut self) {
        let owns_binding = self
            .provider
            .turn
            .borrow()
            .as_ref()
            .is_some_and(|binding| Rc::ptr_eq(binding, &self.binding));
        if owns_binding {
            self.provider.clear_turn();
        }
    }
}

/// One subagent call's row, cleared when the call ends, however it ends.
#[must_use]
pub struct SubagentInvocation {
    provider: Arc<AcpSubagentProvider>,
    call_id: ToolCallId,
}

impl SubagentInvocation {
    /// The completion status captured while the call ran, if any.
    #[must_use]
    pub fn take_completion(&self) -> Option<SubagentStatus> {
        self.provider.take_completion(&self.call_id)
    }
}

impl Drop for SubagentInvocation {
    fn drop(&mut self) {
        self.provider.clear_invocation(&self.call_id);
    }
}

#[async_trait(?Send)]
impl SubagentProvider for AcpSubagentProvider {
    async fn execute(
        &self,
        command: &Command,
        invocation_id: &ToolCallId,
        trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Outcome {
        let Some(turn) = self.turn.borrow().clone() else {
            return Outcome::refused(invocation_id.as_str(), "host_unavailable", false);
        };
        let (outcome, completion) = turn
            .execute(&self.invocations, command, invocation_id, trace_parent)
            .await;
        if let Some(status) = completion {
            self.invocations.note_completion(invocation_id, status);
        }
        outcome
    }

    async fn execute_request(
        &self,
        request: &trogonai_harness_subagent::model_contract::ModelRequest,
        invocation_id: &ToolCallId,
        trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Outcome {
        let Some(turn) = self.turn.borrow().clone() else {
            return Outcome::refused(invocation_id.as_str(), "host_unavailable", false);
        };
        let (outcome, completion) = turn
            .execute_request(&self.invocations, request, invocation_id, trace_parent)
            .await;
        if let Some(status) = completion {
            self.invocations.note_completion(invocation_id, status);
        }
        outcome
    }
}

#[cfg(test)]
mod tests;
