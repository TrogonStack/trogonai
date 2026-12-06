//! Per-call state for managed subagent calls in `trogonai-agent ask`: the work
//! the subagent tool hands back to the executor running the call, and the
//! progress and completion the call reports.
//!
//! The subagent tool is called with no way to reach the [`AskContext`] running
//! it, and the context cannot be lent to the tool, which outlives every call.
//! So no row here holds the context. The tool sends its work to the
//! executor's [`SubagentInvocation`](super::subagent_provider::SubagentInvocation)
//! over the channel a bound row holds, and the executor, which does borrow
//! the context, runs it there, with a progress sink that borrows the same
//! context for as long as that work runs.

mod constants;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use futures_channel::{mpsc, oneshot};
use trogonai_harness_agent::subagent_progress::SubagentProgressBridge;
use trogonai_harness_host::HttpTransport;
use trogonai_harness_subagent::Outcome;
use trogonai_harness_subagent::command::Command;
use trogonai_harness_subagent::model_contract::ModelRequest;
use trogonai_harness_subagent::tool_host::status_publisher::ProgressSink;
use trogonai_harness_types::{SubagentStatus, ToolCall, ToolCallId, ToolLifecycleId};

use super::run::AskContext;
use super::subagent_status_renderer::AskSubagentStatusRenderer;
use constants::WORK_QUEUE_CAPACITY;

/// What the subagent tool asked a bound call to do.
pub(crate) enum SubagentWork {
    Command(Command),
    Request(ModelRequest),
}

/// One piece of [`SubagentWork`] and where its outcome goes.
pub(crate) struct WorkRequest {
    pub(crate) work: SubagentWork,
    /// The asking tool call's span, for a child the work starts.
    pub(crate) trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    pub(crate) reply: oneshot::Sender<Outcome>,
}

/// Records each sample as the call's latest status and publishes it to the
/// tool lifecycle row of the context running the call.
pub(crate) struct AskSubagentProgressSink<'call, 'ctx, T: HttpTransport + Clone + 'static> {
    call: ToolCall,
    lifecycle_id: ToolLifecycleId,
    ctx: &'call AskContext<'ctx, T>,
    last_status: Rc<RefCell<Option<SubagentStatus>>>,
}

impl<T: HttpTransport + Clone + 'static> ProgressSink for AskSubagentProgressSink<'_, '_, T> {
    fn publish(&self, status: &SubagentStatus) {
        *self.last_status.borrow_mut() = Some(status.clone());
        let renderer = AskSubagentStatusRenderer::new(self.ctx);
        SubagentProgressBridge::new(&self.call, self.lifecycle_id.clone(), &renderer, self.ctx).publish(status);
    }
}

struct InvocationRow {
    call: ToolCall,
    lifecycle_id: ToolLifecycleId,
    last_status: Rc<RefCell<Option<SubagentStatus>>>,
    work: mpsc::Sender<WorkRequest>,
}

/// Per-call state while a step's subagent calls run, keyed by call id so
/// concurrent siblings in one admitted group never share a row.
pub(crate) struct SubagentInvocationSlot {
    rows: RefCell<HashMap<ToolCallId, InvocationRow>>,
}

impl SubagentInvocationSlot {
    pub fn new() -> Self {
        Self {
            rows: RefCell::new(HashMap::new()),
        }
    }

    /// Binds `call`, returning the receiving end of the work the tool sends
    /// it. Rebinding a call id replaces its row and closes the old channel.
    pub(crate) fn bind(&self, call: &ToolCall, lifecycle_id: ToolLifecycleId) -> mpsc::Receiver<WorkRequest> {
        let (work, requests) = mpsc::channel(WORK_QUEUE_CAPACITY);
        self.rows.borrow_mut().insert(
            call.id.clone(),
            InvocationRow {
                call: call.clone(),
                lifecycle_id,
                last_status: Rc::new(RefCell::new(None)),
                work,
            },
        );
        requests
    }

    /// Whether `call_id` is bound.
    #[cfg(test)]
    pub(crate) fn is_bound(&self, call_id: &ToolCallId) -> bool {
        self.rows.borrow().contains_key(call_id)
    }

    /// Hands `work` to whoever is serving `call_id`, returning where its
    /// outcome will arrive, or `None` when nobody is.
    pub(crate) fn submit(
        &self,
        call_id: &ToolCallId,
        work: SubagentWork,
        trace_parent: Option<trogonai_harness_telemetry::SpanContext>,
    ) -> Option<oneshot::Receiver<Outcome>> {
        let (reply, outcome) = oneshot::channel();
        self.rows
            .borrow_mut()
            .get_mut(call_id)?
            .work
            .try_send(WorkRequest {
                work,
                trace_parent,
                reply,
            })
            .ok()?;
        Some(outcome)
    }

    /// A sink that publishes the call's progress through `ctx`.
    pub(crate) fn progress_sink<'call, 'ctx, T: HttpTransport + Clone + 'static>(
        &self,
        ctx: &'call AskContext<'ctx, T>,
        call_id: &ToolCallId,
    ) -> Option<AskSubagentProgressSink<'call, 'ctx, T>> {
        let rows = self.rows.borrow();
        let row = rows.get(call_id)?;
        Some(AskSubagentProgressSink {
            call: row.call.clone(),
            lifecycle_id: row.lifecycle_id.clone(),
            ctx,
            last_status: Rc::clone(&row.last_status),
        })
    }

    pub(crate) fn note_completion(&self, call_id: &ToolCallId, status: SubagentStatus) {
        if let Some(row) = self.rows.borrow().get(call_id) {
            *row.last_status.borrow_mut() = Some(status);
        }
    }

    pub(crate) fn take_completion(&self, call_id: &ToolCallId) -> Option<SubagentStatus> {
        self.rows.borrow().get(call_id)?.last_status.borrow_mut().take()
    }

    pub(crate) fn clear(&self, call_id: &ToolCallId) {
        self.rows.borrow_mut().remove(call_id);
    }

    pub(crate) fn clear_all(&self) {
        self.rows.borrow_mut().clear();
    }
}

#[cfg(test)]
mod tests;
