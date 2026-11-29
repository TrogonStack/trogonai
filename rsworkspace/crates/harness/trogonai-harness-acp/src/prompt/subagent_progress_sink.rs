//! Progress and completion capture for managed subagent calls over ACP.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use trogonai_harness_agent::subagent_progress::SubagentProgressBridge;
use trogonai_harness_agent::tool_presentation::{LifecycleDeliveryFailedError, ToolLifecycleSink};
use trogonai_harness_host::HttpTransport;
use trogonai_harness_subagent::tool_host::status_publisher::ProgressSink;
use trogonai_harness_types::lifecycle::ToolLifecycleEvent;
use trogonai_harness_types::{SubagentStatus, ToolCall, ToolCallId, ToolLifecycleId};

use crate::prompt::context::AcpContext;
use crate::prompt::subagent_status_renderer::AcpSubagentStatusRenderer;
use crate::prompt::tool_execution::push_tool_lifecycle;

/// Publishes a call's rows into the live turn, borrowing it only for the push.
struct TurnLifecycleSink<'turn, T> {
    turn: &'turn RefCell<AcpContext<T>>,
}

impl<T> ToolLifecycleSink for TurnLifecycleSink<'_, T> {
    fn push(&self, event: ToolLifecycleEvent) -> Result<(), LifecycleDeliveryFailedError> {
        let mut turn = self.turn.try_borrow_mut().map_err(|_| LifecycleDeliveryFailedError)?;
        push_tool_lifecycle(&mut turn, event)
    }
}

struct AcpSubagentProgressSink<T: HttpTransport + Clone + 'static> {
    turn: Rc<RefCell<AcpContext<T>>>,
    call: ToolCall,
    lifecycle_id: ToolLifecycleId,
    last_status: Rc<RefCell<Option<SubagentStatus>>>,
}

impl<T: HttpTransport + Clone + 'static> ProgressSink for AcpSubagentProgressSink<T> {
    fn publish(&self, status: &SubagentStatus) {
        *self.last_status.borrow_mut() = Some(status.clone());
        let renderer = AcpSubagentStatusRenderer::new(Rc::clone(&self.turn));
        let rows = TurnLifecycleSink { turn: &self.turn };
        let bridge = SubagentProgressBridge::new(&self.call, self.lifecycle_id.clone(), &renderer, &rows);
        bridge.publish(status);
    }
}

struct InvocationRow {
    call: ToolCall,
    lifecycle_id: ToolLifecycleId,
    last_status: Rc<RefCell<Option<SubagentStatus>>>,
}

/// Per-call progress state while a turn's subagent calls run, keyed by call
/// id so concurrent siblings in one admitted group never share a row.
pub(crate) struct SubagentInvocationSlot {
    rows: RefCell<HashMap<ToolCallId, InvocationRow>>,
}

impl SubagentInvocationSlot {
    pub(crate) fn new() -> Self {
        Self {
            rows: RefCell::new(HashMap::new()),
        }
    }

    pub(crate) fn bind(&self, call: &ToolCall, lifecycle_id: ToolLifecycleId) {
        self.rows.borrow_mut().insert(
            call.id.clone(),
            InvocationRow {
                call: call.clone(),
                lifecycle_id,
                last_status: Rc::new(RefCell::new(None)),
            },
        );
    }

    pub(crate) fn progress_sink<T: HttpTransport + Clone + 'static>(
        &self,
        turn: &Rc<RefCell<AcpContext<T>>>,
        call_id: &ToolCallId,
    ) -> Option<Box<dyn ProgressSink>> {
        let rows = self.rows.borrow();
        let row = rows.get(call_id)?;
        Some(Box::new(AcpSubagentProgressSink {
            turn: Rc::clone(turn),
            call: row.call.clone(),
            lifecycle_id: row.lifecycle_id.clone(),
            last_status: Rc::clone(&row.last_status),
        }))
    }

    pub(crate) fn note_completion(&self, call_id: &ToolCallId, status: SubagentStatus) {
        if let Some(row) = self.rows.borrow().get(call_id) {
            *row.last_status.borrow_mut() = Some(status);
        }
    }

    pub(crate) fn take_completion(&self, call_id: &ToolCallId) -> Option<SubagentStatus> {
        let rows = self.rows.borrow();
        let row = rows.get(call_id)?;
        row.last_status.borrow_mut().take()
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
